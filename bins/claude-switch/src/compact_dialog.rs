//! Handover dialog state, consent, and worker lifecycle. Drawing lives in `draw`.
pub(crate) mod agents;
mod choices;
mod draw;
pub(crate) mod editor;
mod review;
mod save_reply;
use crate::compact_open::{self, names};
use crate::compact_runner as runner;
use crate::dialogs::{CANCEL, Dialog, OK};
use crate::native_chat_tab::choices::NativeChoices;
use crate::source::Source;
use crate::state::{AppState, PollJob, Target, poll_job};
use claude_switch_core::{Session, compact};
pub use draw::draw_history_row;
use editor::Editor;
use mdshared_app::job::Job;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textarea::{Area, TabKey, TextArea};
use mdshared_ui::textfield::{FieldHit, TextField};
use mdshared_ui::{gfx::Rect, platform};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;

pub const COMMAND: u32 = 913;
pub const LABEL: &str = "Hand over…";
const MODEL: u32 = 10;
/// The same for "In native agent".
pub(crate) const NATIVE_KEEPS: &str = "The original session was kept: In native agent never deletes it.";
/// The same for "In Claude Desktop".
pub(crate) const DESKTOP_KEEPS: &str =
    "The original session was kept: Switch cannot check that Claude Desktop took the pasted handover.";
/// The same for "In Codex CLI" and "In ChatGPT app".
pub(crate) const ELSEWHERE_KEEPS: &str = "The original session was kept: Switch cannot check that Codex or ChatGPT took the handover, so it never deletes it then.";
/// The first entry of the writer list: Claude Code with Haiku on the session's own account, used
/// unless the user opted into OpenCode (`claude_switch_core::helpers`).
pub(crate) const CLAUDE_ENTRY: &str = "claude";

/// A native endpoint's model in the writer list (roadmap M5 L3): `native:<endpoint>\t<model>`.
pub(crate) const NATIVE_ENTRY: &str = "native:";

/// The endpoint and model of a native writer entry.
pub(crate) fn native_writer(entry: &str) -> Option<(&str, &str)> {
    entry.strip_prefix(NATIVE_ENTRY)?.split_once('\t')
}

/// The writer entries of the native agent's endpoints, with the saved one.
pub(crate) fn native_entries(st: &AppState) -> Vec<String> {
    let saved = native_writer(&st.config.compact.model);
    let models = crate::native_chat_tab::choices::for_requests(&st.config.native_agent.endpoints, saved);
    models.iter().map(|m| format!("{NATIVE_ENTRY}{}\t{}", m.provider, m.id)).collect()
}

/// Every writer: Claude, OpenCode's models as `listed`, the native ones.
fn writer_entries(st: &AppState, listed: Vec<String>) -> Vec<String> {
    [vec![CLAUDE_ENTRY.to_owned()], listed, native_entries(st)].concat()
}

/// How writer entries read, in their order: a native model by its name in the native picker.
pub(crate) fn writer_labels(st: &AppState, entries: &[String]) -> Vec<String> {
    let native = crate::native_chat_tab::endpoint_models(&st.config.native_agent.endpoints);
    let label = |entry: &String| {
        if entry == CLAUDE_ENTRY {
            claude_switch_core::helpers::CLAUDE_LABEL.to_owned()
        } else if let Some((endpoint, id)) = native_writer(entry) {
            let listed = native.iter().map(|(_, _, m)| m).find(|m| m.provider == endpoint && m.id == id);
            format!("{} · {endpoint} (native agent)", listed.map_or(id, |m| m.shown_name()))
        } else {
            entry.clone()
        }
    };
    entries.iter().map(label).collect()
}
const ACCOUNT: u32 = 11;
const REFRESH: u32 = 12;
pub(crate) const EDITOR: u32 = 13;
pub(crate) const BACK: u32 = 14;
pub(crate) const COPY: u32 = 15;
pub(crate) const SAVE: u32 = 16;
const PREV: u32 = 17;
const NEXT: u32 = 18;
const AGENT: u32 = 19;
pub(crate) const NAME_FIELD: u32 = 20;
pub(crate) const DELETE_ORIGINAL: u32 = 22;
/// The review's “More ▾”: Copy and Save as… when the footer has no room for them.
const MORE: u32 = 23;
/// "Open in JSON mode" (Alt+J), as on New session: a new tab's handover opens as a one-off JSON tab.
pub(crate) const JSON_BOX: u32 = 24;
/// "In Codex CLI" and "In ChatGPT app", offered only when installed (`codex_open`).
pub(crate) const CODEX: u32 = 25;
pub(crate) const CHATGPT: u32 = 26;
/// "In native agent" (roadmap M5 L2): a new native tab in the session's folder.
pub(crate) const NATIVE: u32 = 27;
/// Claude Desktop opens as the chosen account with the summary copied.
pub(crate) const DESKTOP: u32 = 29;
const CLAUDE_DESTINATION: u32 = 30;
pub(crate) const NATIVE_DESTINATION: u32 = 31;
pub(crate) const CODEX_DESTINATION: u32 = 32;
pub(crate) const SWITCH_APP: u32 = 33;
pub(crate) const NATIVE_MODEL: u32 = 34;
const RESUME_REVIEW: u32 = 35;
const OPTION: u32 = 100;
const PAGE: usize = 7;

/// Where the window answers a request from the handover channel.
pub type PipeReply = std::sync::mpsc::Sender<Result<crate::handover_pipe::Outcome, String>>;

#[derive(Default)]
pub struct Cache {
    pub(crate) launched: std::collections::HashMap<String, crate::compact_open::LaunchFollow>,
    /// Originals of Claude-to-Claude handovers into a new tab, to go to the Recycle Bin once no
    /// tab runs them any more, each carrying its verified coverage and successor delivery proof (B2).
    pub(crate) left_deletes: Vec<crate::compact_open::LeftDelete>,
    /// Checks of a tab's new session for being a copy to another account (`account_copy`).
    pub(crate) copy_checks: Vec<crate::account_copy::CopyCheck>,
    /// Paid summaries that could not be written. Retry the file save on exit, never the send.
    pub(crate) unsaved: Vec<(String, String)>,
    models: Option<Vec<String>>,
    pub(crate) retiring: Vec<Work>,
    /// Handovers being written, or written, behind the window (`handover_jobs`).
    pub jobs: crate::handover_jobs::Jobs,
    pub startup: Option<crate::compact_open::NewHandover>,
    pub startup_ack: Option<String>,
    /// The handover channel this window claimed at startup, until it serves it.
    pub listener: Option<crate::handover_pipe::Listener>,
    /// Why the channel could not be claimed, shown once the window runs.
    pub listen_failed: Option<String>,
    /// Requests from the channel waiting for Claude Code's installer to end.
    pub held: crate::handover_pipe::Held<(Box<crate::compact_cli::Loaded>, PipeReply)>,
    pub demo: Option<bool>,
    pub demo_long: bool,
    /// Handovers left unopened by an earlier run were looked for (once, after the first scan).
    pub unopened_offered: bool,
    pub history: Option<(String, Vec<PathBuf>)>,
    /// Handover history listing running off the window thread (L11).
    pub(crate) history_job: Option<(String, Job<Option<Vec<PathBuf>>>)>,
    /// Settings › Handovers' agent choice: (name, label), read when that page opens.
    pub settings_agents: Vec<(String, String)>,
    pub auto: crate::auto_handover::Watcher,
    /// Imported sessions whose Hand over dialog opens next (`import_dialog`).
    pub imports: std::collections::VecDeque<crate::import_dialog::Queued>,
    /// Codex CLI and the ChatGPT app, probed off the window thread (`codex_open::Offers`).
    pub(crate) offers: Option<crate::codex_open::Offers>,
    pub(crate) offers_job: Option<Job<crate::codex_open::Offers>>,
    /// Native destination tabs waiting for their first prompt to be accepted by the send gate so
    /// an active goal is copied (and the original's paused) and any saved handover note settled.
    pub(crate) pending_native_handovers: std::collections::HashMap<String, PendingNativeHandover>,
    /// The opening worker captures this plan source before the new tab can send.
    pub(crate) opening_plan: Option<(String, crate::native_chat_tab::PlanSource)>,
    /// Native "Open a copy" transcript duplication running off the window thread (L11).
    pub(crate) copy_job: Option<Job<Result<NativeCopyDone, String>>>,
}

pub(crate) struct PendingNativeHandover {
    pub(crate) source_id: String,
    pub(crate) saved_doc: Option<PathBuf>,
    /// Active goal captured right before `continue_native_here` replaced the source tab in place.
    pub(crate) same_tab_active_goal: Option<String>,
    /// Exact submission ID of the armed handover message; unrelated prompts never settle it.
    pub(crate) submission_id: Option<String>,
}

pub(crate) struct NativeCopyDone {
    pub(crate) source: claude_switch_core::Session,
    pub(crate) title: String,
    pub(crate) copy_title: String,
    pub(crate) new_id: String,
    pub(crate) cwd: PathBuf,
    pub(crate) target: PathBuf,
}

pub(crate) enum Update {
    Loaded(Option<std::sync::Arc<compact::Handover>>, Result<Vec<String>, String>),
    Preview(String),
    Agents(String, Vec<agents::Agent>),
}

pub(crate) type Work = Job<Result<Update, String>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Model,
    Account,
    Agent,
    NativeTarget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Setup,
    Consent,
    Preview,
    History,
}

/// A save of the review's text and what to open once it ended: nothing when the review was parked
/// meanwhile.
type ReviewWrite = (Option<u32>, crate::save_queue::Ticket<Result<PathBuf, String>>);

pub struct Compact {
    pub(crate) session: Session,
    source_tab: Option<u64>,
    /// The tab's account is out of usage: Claude writes on the chosen one (`writes_elsewhere`).
    elsewhere: bool,
    /// A tab runs this session as the chosen account with "This tab, fresh session": continues
    /// there via `/clear` + handover note.
    pub(super) in_place: bool,
    /// A tab runs this session as the chosen account with "This tab, same session": compacts in
    /// place via `/compact` without writing a summary note.
    pub(super) compact_in_place: bool,
    name: String,
    suggested_name: String,
    new_name: TextField,
    name_focused: bool,
    name_hit: Option<FieldHit>,
    program: Option<PathBuf>,
    data: Option<std::sync::Arc<compact::Handover>>,
    models: Vec<String>,
    /// How each of `models` reads (`writer_labels`).
    model_labels: Vec<String>,
    model: usize,
    /// The last handover was written (or tried) by OpenCode: a failure offers Claude instead.
    pub(crate) tried_opencode: bool,
    /// Codex CLI and the ChatGPT app, as installed when the dialog opened.
    pub(crate) offers: crate::codex_open::Offers,
    /// An endpoint of Settings › Native agent has a model: "In native agent" is offered.
    pub(crate) native: bool,
    /// Configured `(endpoint, model)` targets offered by "In native agent".
    pub(crate) native_targets: NativeChoices,
    /// Claude Desktop is available as a handover destination ("In Claude Desktop").
    pub(crate) desktop: bool,
    /// Claude was picked in the writer list by the user.
    pub(crate) claude_chosen: bool,
    /// Said under the writer: who writes and why (`refresh_note`).
    note: Option<String>,
    accounts: Vec<(String, String)>,
    /// The chosen one; past the end while none is.
    account: usize,
    /// Accounts with only paid extra usage left: their rows say so.
    paid: Vec<String>,
    default_agent: Option<String>,
    /// The agent the session ran as (`--agent`, from its transcript's `agent-setting`): what a
    /// new tab starts as, before the Settings default (owner, 2026-12-04). In place keeps it anyway.
    session_agent: Option<String>,
    /// "Open in JSON mode" is offered: Settings › Chat talks to Claude Code through the terminal.
    json_offered: bool,
    /// "Open in JSON mode" is ticked (owner, 2026-12-04): off each time the dialog opens, never
    /// saved, and only for a handover that opens a new tab (quiet with in place).
    json: bool,
    agents: Vec<agents::Agent>,
    agents_loaded: bool,
    agent: usize,
    agent_focus: usize,
    /// Keyboard-focused row inside `Choice::NativeTarget`, kept separate from `scroll` (B16).
    pub(crate) native_target_focus: usize,
    /// Native `Session::version()` captured during `prepare_native_handover_source` (B12).
    source_version: Option<u64>,
    focus: Editor,
    /// The focus put in the box when the transcript was read: the session's own `/compact`
    /// focus (kind `None`) or the Settings text for the kind picked for this session.
    picked: Option<(Option<compact::FocusKind>, String)>,
    preview: TextArea,
    summary_area: Option<Area>,
    has_review: bool,
    review_focus: Option<u32>,
    review_stops: Vec<u32>,
    destination: u32,
    use_desktop: bool,
    review_busy: bool,
    review_write: Option<ReviewWrite>,
    /// What Claude Desktop is being opened with, until that ended. The review may be left,
    /// reopened and edited meanwhile ([`AppState::settle_desktop_review`]).
    handed: Option<review::Handed>,
    prepared: Option<PathBuf>,
    pub(crate) saved: Option<PathBuf>,
    /// The copy saved the moment the model's handover arrived, while it is not yet opened: a
    /// crash keeps it (offered again at the next start); discarding the review deletes it.
    arrived: Option<PathBuf>,
    history: Vec<PathBuf>,
    phase: Phase,
    choice: Option<Choice>,
    scroll: usize,
    edit_area: Rect,
    cell_width: f32,
    job: Option<Work>,
    saving: Option<mpsc::Receiver<Result<Option<()>, String>>>,
    message: Option<(String, bool)>,
    /// For native sources: "Archive the original session afterwards" (unticked by default).
    /// For Claude sources: "Delete the original session afterwards" (Claude CLI only).
    pub(crate) delete_original: bool,
    /// Where the review's “More ▾” was drawn, when Copy and Save as… were folded into it.
    more_at: Option<Rect>,
    /// `job` writes the handover: the dialog closes and it goes on in the background.
    generating: bool,
    /// The handover was opened (in the CLI or elsewhere): closing does not keep it.
    acted: bool,
    /// Queued background Codex opening id while "In Codex CLI" is starting (`codex_open`).
    opening_codex: Option<u64>,
    /// A review that opened by itself ignores keys, and clicks that act, until then.
    settle_until: Option<Instant>,
    /// A review that opened by itself has the dialog focused, not its editor or name field:
    /// typing edits nothing until a click in one of them, or Tab.
    unfocused: bool,
    /// An imported session: its path pairs (the project folder's first) and whether this
    /// machine writes Windows paths. Told to the summary, and fixed in the note it writes.
    import: Option<(Vec<claude_switch_core::import::Pair>, bool)>,
}

impl Drop for Compact {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
    }
}

impl AppState {
    /// Reads every account's agents for the Settings choice (local files only, never Claude).
    pub fn load_settings_agents(&mut self) {
        let per_account: Vec<_> = self
            .config
            .accounts
            .iter()
            .map(|account| {
                let found = match &self.source {
                    Source::Real(roots) => agents::discover_account(roots, account, || false),
                    Source::Demo => choices::demo_agents(&account.slug),
                };
                (account.name.clone(), found)
            })
            .collect();
        self.compact.settings_agents = agents::settings_choices(&per_account);
    }

    /// A notice in the open handover dialog (not an error).
    pub fn compact_notice(&mut self, text: String) {
        if let Some(Dialog::Compact(dialog)) = &mut self.dialog {
            dialog.message = Some((text, false));
        }
    }

    /// The OpenCode models last listed in this window, if any.
    pub fn listed_models(&self) -> Option<&[String]> {
        self.compact.models.as_deref()
    }
}

impl Cache {
    /// Cancels a worker nobody waits for; the window's exit waits for it to end.
    pub(crate) fn retire(&mut self, work: Work) {
        work.cancel();
        self.retiring.push(work);
    }

    /// Models listed from Settings › Sessions, shared with the handover dialog.
    pub fn set_listed_models(&mut self, models: Vec<String>) {
        self.models = Some(models);
    }
}

impl AppState {
    pub fn start_compact(&mut self) {
        if let Some(request) = self.compact.startup.take() {
            let result = self.open_handover_tab(request);
            if let Some(key) = self.compact.startup_ack.take() {
                crate::compact_cli::acknowledge(&key, result.is_ok());
            }
            if let Err(e) = result {
                self.error("Could not open handover", e);
            }
        }
        if let Some(preview) = self.compact.demo.take() {
            self.apply_scan(crate::demo::scan(&self.config));
            self.select_first();
            self.ask_compact(false);
            if preview && let Some(Dialog::Compact(dialog)) = &mut self.dialog {
                dialog.phase = Phase::Preview;
                let mut text = demo_text(&dialog.name);
                if self.compact.demo_long {
                    text.push_str(&"\nSynthetic handover evidence.".repeat(600));
                }
                dialog.preview.set_text(&text);
                dialog.has_review = true;
            }
        }
    }

    pub fn forget_handover_consents(&mut self) {
        if let Source::Real(roots) = &self.source {
            match claude_switch_core::config::update_compact(roots, |p| {
                p.consents.clear();
                Ok(())
            }) {
                Ok(prefs) => self.config.compact = prefs,
                Err(e) => {
                    self.error("Could not forget consents", e.to_string());
                    return;
                }
            }
        } else {
            self.config.compact.consents.clear();
        }
        self.toast("Handover provider consents cleared.".into(), Instant::now());
    }

    pub fn load_handover_history(&mut self, id: &str) {
        if let Some((_, old)) = self.compact.history_job.take() {
            old.cancel();
        }
        match &self.source {
            Source::Real(roots) => {
                // Keep cached result if we already listed this session id; otherwise list off the
                // window thread so selecting sessions never blocks input on cold storage (L11).
                if self.compact.history.as_ref().is_some_and(|(cached, _)| cached == id) {
                    return;
                }
                self.compact.history = None;
                let roots = roots.clone();
                let target = id.to_owned();
                let target_for_worker = target.clone();
                if let Ok(job) = Job::start(self.wake_fn(), move |cancel, _| {
                    if cancel.cancelled() {
                        return None;
                    }
                    compact::list(&roots, &target_for_worker).ok()
                }) {
                    self.compact.history_job = Some((target, job));
                }
            }
            Source::Demo => self.compact.history = None,
        }
    }

    pub fn ask_compact(&mut self, history: bool) {
        let Some(session) = self.selected_session().cloned() else { return };
        self.ask_compact_session(session, history);
    }

    pub fn ask_compact_session(&mut self, session: Session, history: bool) {
        self.ask_compact_for(session, None, history);
    }

    pub fn ask_tab_compact(&mut self, tab: u64, account: Option<&str>) {
        if let Some(native_id) = self.tabs.get(tab).and_then(|t| t.native.as_ref()).map(|n| n.session.clone()) {
            match self.prepare_native_handover_source(&native_id, Some(tab), None) {
                Ok((session, open_tab, version)) => {
                    self.ask_compact_with_version(session, account, open_tab, version, false);
                }
                Err(why) => self.warn("Handover not started", why),
            }
            return;
        }
        let Some(id) = self.recheck_tab_identity(tab) else {
            self.warn("Session not verified", "Choose the exact session from the Sessions list.".into());
            return;
        };
        let Some(session) = self.by_id.get(&id).and_then(|&i| self.sessions.get(i)).cloned() else {
            self.refresh(Instant::now());
            self.warn(
                "Session not indexed yet",
                "Try the handover again after the Sessions list refreshes. If it is still missing, use Refresh.".into(),
            );
            return;
        };
        let tab_account = account.map(str::to_owned).or_else(|| self.tabs.get(tab).and_then(|t| t.account.clone()));
        self.ask_compact_with_version(session, tab_account.as_deref(), Some(tab), None, false);
    }

    #[cfg(test)]
    pub(crate) fn compact_source(&self) -> Option<(&str, Option<u64>)> {
        match &self.dialog {
            Some(Dialog::Compact(dialog)) => Some((&dialog.session.id, dialog.source_tab)),
            _ => None,
        }
    }

    pub fn ask_compact_for(&mut self, session: Session, account: Option<&str>, history: bool) {
        if !history && session.is_native() {
            let id = session.id.clone();
            match self.prepare_native_handover_source(&id, None, Some(session)) {
                Ok((prepared, open_tab, version)) => {
                    self.ask_compact_with_version(prepared, account, open_tab, version, false);
                }
                Err(why) => self.warn("Handover not started", why),
            }
            return;
        }
        self.ask_compact_with_version(session, account, None, None, history);
    }

    fn ask_compact_with_version(
        &mut self,
        session: Session,
        account: Option<&str>,
        source_tab: Option<u64>,
        source_version: Option<u64>,
        history: bool,
    ) {
        // One handover a session at a time: a written or failed one opens instead.
        if !history && self.background_handover_of(&session.id, Instant::now()) {
            return;
        }
        // Nor while one is continuing in its tab, or an automatic one is being made: a second
        // would give the session two continuations (review C2, 2026-12-03).
        if !history && let Some(why) = self.handover_continuing(&session.id) {
            self.warn("Handover not started", why);
            return;
        }
        if !history && let Some(why) = source_tab.and_then(|tab| self.native_handover_refused(tab)) {
            self.warn("Handover not started", why.into());
            return;
        }
        if let Source::Real(roots) = &self.source {
            // A different window may have saved the default since this window opened.
            self.config.compact = claude_switch_core::config::load(roots).compact;
            self.ensure_codex_offers();
        }
        let mut dialog = Compact::new_with_tab(self, session, account, source_tab);
        dialog.source_version = source_version;
        let notice = if account.is_none() && !history { self.account_to_start().1 } else { None };
        if history {
            dialog.phase = Phase::History;
            if let Source::Real(roots) = &self.source {
                match compact::list(roots, &dialog.session.id) {
                    Ok(files) => dialog.history = files,
                    Err(e) => dialog.error(format!("Could not list handovers: {e}")),
                }
            }
        } else if self.source.is_demo() {
            let kind = compact::FocusKind::NonCode;
            let text = self.config.compact.focus_text(kind).to_owned();
            dialog.focus.set(text.clone());
            dialog.picked = Some((Some(kind), text));
            let listed = vec!["demo/summary-fast".to_owned(), "demo/summary-thorough".to_owned()];
            dialog.set_writers(self, writer_entries(self, listed.clone()));
            self.compact.models = Some(listed);
        } else if !dialog.compact_in_place {
            dialog.load(self, false);
        }
        if let Some(notice) = notice.filter(|_| dialog.message.is_none()) {
            dialog.message = Some((notice, false));
        }
        self.dialog = Some(Dialog::Compact(Box::new(dialog)));
    }

    /// Probes whether Codex CLI and the ChatGPT app are installed on a background thread and
    /// caches the answer for handover reviews (`take_compact_jobs`).
    pub(crate) fn ensure_codex_offers(&mut self) {
        if !self.source.is_demo() {
            self.probe_codex_offers_with(crate::codex_open::Offers::detect);
        }
    }

    pub(crate) fn probe_codex_offers_with<F>(&mut self, detect: F)
    where
        F: FnOnce() -> crate::codex_open::Offers + Send + 'static,
    {
        if self.compact.offers_job.is_some() {
            return;
        }
        if let Ok(job) = Job::start(self.wake_fn(), move |_, _| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(detect)).unwrap_or_default()
        }) {
            self.compact.offers_job = Some(job);
        }
    }

    pub fn take_compact_jobs(&mut self) -> bool {
        let mut changed = false;
        if let Some((id, job)) = &self.compact.history_job {
            match poll_job(job) {
                PollJob::Done(files) => {
                    let id = id.clone();
                    self.compact.history_job = None;
                    if self.selected.as_deref() == Some(id.as_str()) {
                        self.compact.history = files.map(|f| (id, f));
                        changed = true;
                    }
                }
                PollJob::Panicked => {
                    self.compact.history_job = None;
                }
                PollJob::Pending => {}
            }
        }
        if let Some(job) = &self.compact.offers_job {
            match poll_job(job) {
                PollJob::Done(offers) => {
                    self.compact.offers = Some(offers);
                    self.compact.offers_job = None;
                    if let Some(Dialog::Compact(dialog)) = &mut self.dialog {
                        dialog.offers = offers;
                    }
                    for bg in &mut self.compact.jobs.list {
                        bg.dialog.offers = offers;
                    }
                    changed = true;
                }
                PollJob::Panicked => {
                    self.compact.offers_job = None;
                }
                PollJob::Pending => {}
            }
        }
        changed |= self.take_native_copy_job(Instant::now());
        self.compact.retiring.retain(Job::running);
        let Some(Dialog::Compact(mut dialog)) = self.dialog.take_if(|d| matches!(d, Dialog::Compact(_))) else {
            return changed;
        };
        if let Some(job) = &dialog.job
            && !job.running()
        {
            let result = job.take().unwrap_or_else(|| Err("The handover worker stopped unexpectedly.".into()));
            dialog.job = None;
            dialog.apply(self, result);
            changed = true;
        }
        if let Some(rx) = &dialog.saving
            && let Some(result) = save_reply::take(rx)
        {
            dialog.saving = None;
            match result {
                Ok(Some(())) => dialog.message = Some(("Saved a Markdown copy.".into(), false)),
                Ok(None) => {}
                Err(e) => dialog.error(e),
            }
            changed = true;
        }
        self.dialog = Some(Dialog::Compact(dialog));
        changed
    }

    /// A Compact dialog's job is still running (it may be writing a session file).
    pub(crate) fn compact_dialog_working(&self) -> bool {
        matches!(&self.dialog, Some(Dialog::Compact(dialog)) if dialog.job.as_ref().is_some_and(Job::running))
    }

    pub fn cancel_compact_work(&mut self) -> bool {
        if let Some(Dialog::Compact(dialog)) = &mut self.dialog
            && let Some(job) = dialog.job.take()
        {
            job.cancel();
            self.compact.retiring.push(job);
        }
        self.cancel_background_handovers();
        self.compact.retiring.retain(Job::running);
        !self.compact.retiring.is_empty()
    }
}

/// Tests only note the text: the clipboard is the user's.
fn copy_text(text: &str) {
    #[cfg(test)]
    tests::COPIED.with(|copied| text.clone_into(&mut copied.borrow_mut()));
    #[cfg(not(test))]
    platform::set_clipboard_text(text);
}

impl Compact {
    fn new(st: &AppState, session: Session, account: Option<&str>) -> Self {
        Self::new_with_tab(st, session, account, None)
    }

    fn new_with_tab(st: &AppState, session: Session, account: Option<&str>, source_tab: Option<u64>) -> Self {
        let accounts: Vec<_> = st.config.accounts.iter().map(|a| (a.slug.clone(), a.name.clone())).collect();
        let account = account.map(str::to_owned).or_else(|| st.account_to_start().0);
        let account = account.map_or(accounts.len(), |a| accounts.iter().position(|(slug, _)| *slug == a).unwrap_or(0));
        let name = st.title_of(&session).to_owned();
        let suggested_name = names::suggest(&name);
        let mut new_name = crate::fieldmouse::undoable();
        new_name.set_text(&suggested_name);
        // Claude Code `agent-setting` scans up to 64 MiB and only applies to Claude transcripts;
        // skip it completely for native sessions (L11).
        let session_agent =
            if session.is_native() { None } else { claude_switch_core::sessions::agent_setting(&session.file) };
        let native_targets = NativeChoices::new(&st.config.native_agent.endpoints);
        let is_native_source = session.is_native();
        let desktop = if st.source.is_demo() { is_native_source } else { cfg!(windows) && !st.desktop_missing() };
        let models = writer_entries(st, Vec::new());
        let mut this = Self {
            source_tab,
            elsewhere: false,
            in_place: false,
            compact_in_place: false,
            session,
            name,
            suggested_name,
            new_name,
            name_focused: false,
            name_hit: None,
            accounts,
            account,
            paid: Vec::new(),
            default_agent: st.config.compact.default_agent.clone(),
            session_agent,
            json_offered: st.config.chat.engine() == claude_switch_core::config::ChatEngine::Terminal,
            json: false,
            agents: Vec::new(),
            agents_loaded: false,
            agent: 0,
            agent_focus: 0,
            native_target_focus: 0,
            source_version: None,
            program: None,
            data: None,
            model_labels: writer_labels(st, &models),
            models,
            model: 0,
            tried_opencode: false,
            offers: if st.source.is_demo() { Default::default() } else { st.compact.offers.unwrap_or_default() },
            native: !native_targets.list.is_empty(),
            native_targets,
            desktop,
            claude_chosen: false,
            note: None,
            focus: Editor::default(),
            picked: None,
            preview: TextArea::new()
                .labels(mdshared_ui::textfield::EditLabels::default())
                .tab_key(TabKey::MoveFocus)
                .timer_name("handover-summary"),
            summary_area: None,
            has_review: false,
            review_focus: None,
            review_stops: Vec::new(),
            destination: CLAUDE_DESTINATION,
            use_desktop: false,
            review_busy: false,
            review_write: None,
            handed: None,
            prepared: None,
            saved: None,
            arrived: None,
            history: Vec::new(),
            phase: Phase::Setup,
            choice: None,
            scroll: 0,
            edit_area: Rect::default(),
            cell_width: 1.0,
            job: None,
            saving: None,
            message: None,
            // Claude CLI handovers keep main's default (ticked); native sources show no delete box.
            delete_original: !is_native_source,
            more_at: None,
            generating: false,
            acted: false,
            opening_codex: None,
            settle_until: None,
            unfocused: false,
            import: None,
        };
        this.reset_agents();
        this.check_in_place(st);
        this.refresh_note(st);
        this.refresh_paid(st);
        this
    }

    /// "Open in JSON mode" can be changed: offered, and the handover opens a new tab.
    pub(super) fn json_enabled(&self) -> bool {
        self.claude_cli() && self.json_offered && !self.in_place
    }

    /// Open in CLI opens the handover's new tab in JSON mode.
    pub(super) fn json_wanted(&self) -> bool {
        self.json && self.json_enabled()
    }

    pub(super) fn check_in_place(&mut self, st: &AppState) {
        if self.session.is_native() {
            self.in_place = false;
            self.compact_in_place = false;
            return;
        }
        let account = self.accounts.get(self.account).map(|a| a.0.as_str());
        // An imported session has no tab here; a local one with its id is not it.
        self.in_place = self.import.is_none()
            && account.is_some()
            && st.in_place_target(&self.session.id, account, self.source_tab).is_some();
        self.compact_in_place = self.import.is_none()
            && account.is_some()
            && st.compact_in_place_target(&self.session.id, account, self.source_tab).is_some();
    }

    #[cfg(test)]
    pub(crate) fn notice_text(&self) -> Option<&str> {
        self.message.as_ref().map(|(text, _)| text.as_str())
    }

    /// Why "Hand over" cannot run now, said in the dialog beside the disabled button. `None`
    /// while the window still reads OpenCode's models, and once a model can be chosen.
    pub(crate) fn make_blocked(&self) -> Option<&'static str> {
        // Claude is always in the list: only an empty list (never, today) blocks.
        (self.job.is_none() && self.models.is_empty()).then_some("No handover writer is available.")
    }

    /// Notes which accounts have only paid extra usage left now.
    pub(super) fn refresh_paid(&mut self, st: &AppState) {
        self.paid = self.accounts.iter().filter(|(slug, _)| st.usage.only_paid(slug)).map(|a| a.0.clone()).collect();
    }

    /// How account `i` reads in the list and once chosen.
    pub(crate) fn account_label(&self, i: usize) -> std::borrow::Cow<'_, str> {
        match self.accounts.get(i) {
            Some((slug, name)) if self.paid.contains(slug) => format!("{name} (uses paid extra usage)").into(),
            Some((_, name)) => name.as_str().into(),
            None => "Choose an account".into(),
        }
    }

    fn set_writers(&mut self, st: &AppState, models: Vec<String>) {
        self.model_labels = writer_labels(st, &models);
        self.models = models;
    }

    /// How writer `i` reads in the dialog: Claude with the account it writes on.
    pub(crate) fn writer(&self, i: usize) -> std::borrow::Cow<'_, str> {
        match self.accounts.get(self.account) {
            Some((_, name)) if self.elsewhere && self.models[i] == CLAUDE_ENTRY => {
                format!("Claude (Haiku, on {name})").into()
            }
            _ => self.model_labels[i].as_str().into(),
        }
    }

    /// What the dialog says about the writer under its choice (Claude is named where it is used).
    pub(crate) fn refresh_note(&mut self, st: &AppState) {
        self.elsewhere = self.writes_elsewhere(st);
        self.note = self.models.get(self.model).filter(|m| *m == CLAUDE_ENTRY).map(|_| {
            let Some((slug, name)) = self.accounts.get(self.account) else {
                return "Choose the account to open as first: Claude writes the summary with it.".into();
            };
            if self.elsewhere && st.usage.only_paid(slug) {
                return format!("Claude writes the summary with Haiku as {name}, on paid extra usage.");
            }
            if self.elsewhere {
                return format!("Claude writes the summary with Haiku as {name}, whose plan pays.");
            }
            st.config.helpers.why_claude(&st.config.compact).unwrap_or_else(|| {
                "Claude writes the summary with Haiku on the account that owns the session (your plan pays).".into()
            })
        });
    }

    /// The accounts Claude writes on, in order: the one the session's tab runs as, then the one it
    /// opens as ("Hand over to X": the account at its limit may not answer). One known to be out
    /// of usage is not asked, and none is while no account is chosen.
    pub(crate) fn writers(&self, st: &AppState) -> Vec<claude_switch_core::Account> {
        let Some((opens_as, _)) = self.accounts.get(self.account) else { return Vec::new() };
        let runs_as = self.source_tab.and_then(|tab| st.tabs.get(tab)?.account.clone());
        let runs_as = runs_as.filter(|_| !self.writes_elsewhere(st));
        claude_switch_core::helpers::writer_accounts(&st.config, runs_as.as_deref(), opens_as)
            .into_iter()
            .cloned()
            .collect()
    }

    /// The tab's account is out of usage, or has only paid extra usage left, and another one is
    /// chosen: only that one is asked to write.
    fn writes_elsewhere(&self, st: &AppState) -> bool {
        self.source_tab.is_some_and(|tab| {
            let runs_as = st.tabs.get(tab).and_then(|t| t.account.as_deref());
            let opens_as = self.accounts.get(self.account).map(|a| a.0.as_str());
            runs_as.is_some_and(|own| Some(own) != opens_as && (st.usage.only_paid(own) || st.tab_out_of_usage(tab)))
        })
    }

    fn error(&mut self, text: String) {
        self.message = Some((text, true));
    }

    pub(super) fn load(&mut self, st: &AppState, refresh: bool) {
        if self.job.is_some() || st.source.is_demo() {
            return;
        }
        // OpenCode's models are listed only after the user said yes to OpenCode (`helpers`).
        self.program = if st.config.helpers.handover { runner::opencode().ok() } else { None };
        let program = self.program.clone();
        let read = self.data.is_none();
        let (session, name) = (self.session.clone(), self.name.clone());
        // The goal Switch keeps for the session goes into the handover (`view::chat::goal`).
        let goal = st.marks.goal(&session.id).map(str::to_owned);
        let models = (!refresh).then(|| st.compact.models.clone()).flatten();
        self.message = None;
        self.job = Job::start(st.wake_fn(), move |cancel, _| {
            let data = if read {
                Some(
                    compact::Handover::read_cancel(session, name, || cancel.cancelled())
                        .map(|data| data.with_goal(goal.as_deref()))
                        .map(std::sync::Arc::new)
                        .map_err(|e| format!("Could not read the transcript: {e}"))?,
                )
            } else {
                None
            };
            let models = match program {
                Some(program) => models.map_or_else(|| runner::list(&program, || cancel.cancelled()), Ok),
                None => Ok(Vec::new()),
            };
            Ok(Update::Loaded(data, models))
        })
        .map_err(|_| self.error("Could not start the handover worker.".into()))
        .ok();
    }

    fn apply(&mut self, st: &mut AppState, result: Result<Update, String>) {
        match result {
            Ok(Update::Loaded(data, models)) => {
                if let Some(data) = data {
                    let picked = data.chosen_focus(&st.config.compact);
                    self.focus.set(picked.1.clone());
                    self.picked = Some(picked);
                    self.data = Some(data);
                    self.tell_import();
                }
                match models {
                    Ok(listed) => {
                        let models = writer_entries(st, listed.clone());
                        let writer = match st.config.helpers.handover_writer(&st.config.compact) {
                            claude_switch_core::helpers::Writer::OpenCode(model) => model,
                            claude_switch_core::helpers::Writer::Claude => CLAUDE_ENTRY.into(),
                        };
                        // An explicit choice (Claude included) survives Refresh models.
                        let selected = self
                            .models
                            .get(self.model)
                            .filter(|_| self.model > 0 || self.claude_chosen)
                            .unwrap_or(&writer);
                        self.model = models.iter().position(|m| m == selected).unwrap_or(0);
                        if !listed.is_empty() {
                            st.compact.models = Some(listed);
                        }
                        self.set_writers(st, models);
                        self.refresh_note(st);
                    }
                    // Claude stays available: the failed list is said, not a blocked dialog.
                    Err(e) => {
                        self.set_writers(st, writer_entries(st, Vec::new()));
                        self.model = 0;
                        self.error(format!("{e} Claude writes the handover meanwhile."));
                    }
                }
            }
            Ok(Update::Preview(text)) => {
                // An imported session's old paths, left by the summary, in their new form.
                let text = match &self.import {
                    Some((pairs, windows)) => claude_switch_core::import::check_note(&text, pairs, *windows),
                    None => text,
                };
                // A real run of the OpenCode model counts as a test: a success clears a failure.
                if self.tried_opencode && !st.source.is_demo() {
                    let model = self.models.get(self.model).cloned().unwrap_or_default();
                    st.record_helper_run(model, Ok(()));
                }
                self.preview.set_text(&text);
                self.has_review = true;
                self.phase = Phase::Preview;
                self.saved = None;
                self.review_focus = None;
                self.keep_on_arrival(st);
            }
            Ok(Update::Agents(slug, agents)) if self.accounts.get(self.account).is_some_and(|a| a.0 == slug) => {
                self.apply_agents(agents);
            }
            Ok(Update::Agents(..)) => {}
            Err(e) => {
                // An OpenCode run that failed: automatic handovers go to Claude until it works again.
                if self.tried_opencode && self.generating && !st.source.is_demo() {
                    let model = self.models.get(self.model).cloned().unwrap_or_default();
                    st.record_helper_run(model, Err(e.clone()));
                }
                self.error(e)
            }
        }
    }

    fn make(&mut self, st: &mut AppState, approve: bool) {
        if let Err(why) =
            st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())
        {
            self.error(why);
            return;
        }
        let account = self.accounts.get(self.account).map(|a| a.0.as_str());
        if self.import.is_none()
            && account.is_some()
            && let Some(tab) = st.compact_in_place_target(&self.session.id, account, self.source_tab)
        {
            if let Some(job) = self.job.take() {
                job.cancel();
                st.compact.retiring.push(job);
            }
            match st.start_compact_in_place(tab, &self.session, "dialog, compact in place", false, None) {
                Ok(()) => self.acted = true,
                Err(why) => self.error(why),
            }
            return;
        }
        if self.job.is_some() {
            return;
        }
        let Some(model) = self.models.get(self.model).cloned() else { return };
        if model == CLAUDE_ENTRY {
            return self.make_with_claude(st);
        }
        if let Some((endpoint, id)) = native_writer(&model) {
            let (endpoint, id) = (endpoint.to_owned(), id.to_owned());
            return self.make_with_native(st, &endpoint, &id, approve);
        }
        let Some(provider) = compact::provider(&model) else { return };
        self.message = None;
        self.tried_opencode = true;
        if st.source.is_demo() {
            if !approve && !st.config.compact.consents.contains(provider) {
                self.phase = Phase::Consent;
            } else {
                st.config.compact.consents.insert(provider.into());
                st.config.compact.model = model;
                self.apply(st, Ok(Update::Preview(demo_text(&self.name))));
            }
            return;
        }
        let (Some(program), Some(data)) = (self.program.clone(), self.data.clone()) else { return };
        let Source::Real(roots) = &st.source else { return };
        let mut ask = false;
        let result = claude_switch_core::config::update_compact(roots, |prefs| {
            if !approve && !prefs.consents.contains(provider) {
                ask = true;
                return Err(claude_switch_core::Refusal::Invalid("Provider consent required.".into()));
            }
            prefs.consents.insert(provider.into());
            prefs.model = model.clone();
            Ok(())
        });
        match result {
            Ok(prefs) => st.config.compact = prefs,
            Err(_) if ask => {
                self.phase = Phase::Consent;
                return;
            }
            Err(e) => {
                self.error(format!("Could not remember handover consent: {e}"));
                return;
            }
        }
        self.phase = Phase::Setup;
        // Logged when Make is pressed: opening the dialog (also from a usage warning, or by an
        // automatic start that asks first and logs itself) starts nothing (review F25).
        let cli_dir = self
            .accounts
            .get(self.account)
            .and_then(|(slug, _)| claude_switch_core::account(&st.config, slug).ok())
            .map(|a| a.cli_dir.clone());
        let set = self
            .source_tab
            .and_then(|tab| st.tabs.get(tab))
            .map_or(st.config.compact.auto_point, |t| t.auto.effective_point(st.config.compact.auto_point));
        crate::auto_handover::log_handover(roots, "dialog", &self.session, cli_dir.as_deref(), set);
        let focus = self.focus.text.clone();
        let roots = roots.clone();
        let hold = self.hold_parts(st);
        self.job = Job::start(st.wake_fn(), move |cancel, _| {
            let _hold = hold;
            runner::make(&roots, &program, &model, &data, &focus, || cancel.cancelled()).map(Update::Preview)
        })
        .map_err(|_| self.error("Could not start the handover worker.".into()))
        .ok();
        // The dialog closes and the model writes in the background (`handover_jobs`).
        self.generating = self.job.is_some();
    }

    /// Writes the handover with Claude (Haiku) on the account that owns the session: no provider
    /// consent, the user's own plan. Also "Do it with Claude instead" after OpenCode failed.
    pub(crate) fn make_with_claude(&mut self, st: &mut AppState) {
        if let Err(why) =
            st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())
        {
            self.error(why);
            return;
        }
        if self.accounts.get(self.account).is_none() {
            return self.error("Choose an account.".into());
        }
        self.message = None;
        self.tried_opencode = false;
        self.model = 0;
        if st.source.is_demo() {
            self.apply(st, Ok(Update::Preview(demo_text(&self.name))));
            return;
        }
        let Some(data) = self.data.clone() else { return };
        let Source::Real(roots) = &st.source else { return };
        let accounts = self.writers(st);
        self.phase = Phase::Setup;
        let cli_dir = self
            .accounts
            .get(self.account)
            .and_then(|(slug, _)| claude_switch_core::account(&st.config, slug).ok())
            .map(|a| a.cli_dir.clone());
        let set = self
            .source_tab
            .and_then(|tab| st.tabs.get(tab))
            .map_or(st.config.compact.auto_point, |t| t.auto.effective_point(st.config.compact.auto_point));
        crate::auto_handover::log_handover(roots, "dialog, Claude", &self.session, cli_dir.as_deref(), set);
        let focus = self.focus.text.clone();
        let hold = self.hold_parts(st);
        self.job = Job::start(st.wake_fn(), move |cancel, _| {
            let _hold = hold;
            let program = runner::claude()?;
            runner::make_with_claude(&program, &accounts, &data, &focus, || cancel.cancelled()).map(Update::Preview)
        })
        .map_err(|_| self.error("Could not start the handover worker.".into()))
        .ok();
        self.generating = self.job.is_some();
    }

    /// Writes the handover with a native endpoint's model (roadmap M5 L3), after the same consent as
    /// an OpenCode provider: the session's text goes to that endpoint.
    fn make_with_native(&mut self, st: &mut AppState, endpoint: &str, model: &str, approve: bool) {
        if let Err(why) =
            st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())
        {
            self.error(why);
            return;
        }
        self.message = None;
        self.tried_opencode = false;
        let provider = format!("{NATIVE_ENTRY}{endpoint}");
        if !approve && !st.config.compact.consents.contains(&provider) {
            self.phase = Phase::Consent;
            return;
        }
        if st.source.is_demo() {
            st.config.compact.consents.insert(provider);
            self.apply(st, Ok(Update::Preview(demo_text(&self.name))));
            return;
        }
        let Source::Real(roots) = &st.source else { return };
        // Only the consent is kept: the remembered OpenCode model, which automatic handovers use,
        // stays as it was.
        match claude_switch_core::config::update_compact(roots, |prefs| {
            prefs.consents.insert(provider.clone());
            Ok(())
        }) {
            Ok(prefs) => st.config.compact = prefs,
            Err(e) => return self.error(format!("Could not remember handover consent: {e}")),
        }
        let Some(data) = self.data.clone() else { return };
        let found = st.config.native_agent.endpoints.iter().find(|e| e.name == endpoint).cloned();
        let Some(e) = found else {
            return self.error(format!("The endpoint {endpoint} is no longer in Settings › Native tabs › Models."));
        };
        let source = st.source.clone();
        let model = model.to_owned();
        self.phase = Phase::Setup;
        let set = self
            .source_tab
            .and_then(|tab| st.tabs.get(tab))
            .map_or(st.config.compact.auto_point, |t| t.auto.effective_point(st.config.compact.auto_point));
        crate::auto_handover::log_handover(roots, "dialog, native agent", &self.session, None, set);
        let focus = self.focus.text.clone();
        let hold = self.hold_parts(st);
        self.job = Job::start(st.wake_fn(), move |cancel, _| {
            let mut config = crate::native_chat_tab::config_for(&source, &e, &model, None)?;
            config.effort = Some(claude_switch_agent::Effort::Medium);
            let _hold = hold;
            data.make_consented(&focus, claude_switch_core::compact::PART_CHARS, |input| {
                if cancel.cancelled() {
                    return Err("Stopped.".into());
                }
                claude_switch_agent::probe::complete(&config, crate::native_chat_tab::SUMMARIZER, input)
            })
            .map(Update::Preview)
        })
        .map_err(|_| self.error("Could not start the handover worker.".into()))
        .ok();
        self.generating = self.job.is_some();
    }

    /// This writer has no part in the saved parts of an open native tab: the tab's own background
    /// writer stands back until it is done.
    fn hold_parts(&self, st: &AppState) -> Option<claude_switch_agent::compaction::Hold> {
        st.native_session(self.source_tab?).map(|session| session.hold_parts())
    }

    /// "Do it with Claude instead" on a failed OpenCode handover: never offered by itself.
    pub(crate) fn retry_with_claude(&mut self, st: &mut AppState) -> bool {
        self.phase = Phase::Setup;
        self.make_with_claude(st);
        self.generating
    }

    fn export(&mut self, st: &AppState) {
        if self.saving.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let reply = save_reply::Reply::new(tx, st.wake_fn());
        let text = self.preview.text().to_owned();
        platform::pick_save_async(&PathBuf::from("handover.md"), move |file| {
            let result = file
                .map(|path| {
                    // Save As cannot overwrite any existing file, including the original transcript.
                    compact::export(&path, &text).map_err(|e| format!("Could not save the Markdown copy: {e}"))
                })
                .transpose();
            reply.complete(result);
        });
        self.saving = Some(rx);
    }

    fn open(&mut self, st: &mut AppState, now: Instant) -> Result<(), String> {
        st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())?;
        // Where it continues is judged again now: a ticked JSON box shown for a new tab is never
        // dropped silently because the session's tab can now continue in place.
        let json = self.json_wanted();
        self.check_in_place(st);
        if json && self.in_place {
            return Err("The handover now continues in this session's tab, where Open in JSON mode does not apply.                 Choose again: Continue here, or another account for a new tab."
                .into());
        }
        let dropped = self.check_agents_now(st);
        if let Some(notice) = &dropped {
            st.toast(notice.clone(), now);
        }
        let Some((account, _)) = self.accounts.get(self.account).cloned() else {
            return Err("Choose an account.".into());
        };
        // Checked again here: one may have started in its tab since the dialog opened (C2).
        if let Some(why) = st.handover_continuing(&self.session.id) {
            return Err(why);
        }
        st.auto_give_way(&self.session.id);
        let name = if self.new_name.text() == self.suggested_name {
            names::suggest(&self.name)
        } else {
            names::validate(self.new_name.text())?.to_owned()
        };
        let Source::Real(roots) = &st.source else {
            let deleted = if self.delete_original { "; the original would be deleted (nothing was)" } else { "" };
            st.toast(format!("Demo: would open “{name}”{deleted}"), now);
            return Ok(());
        };
        compact_open::validate_prompt(self.preview.text())?;
        use crate::handover_progress::Phase as Step;
        let saved = match self.take_review_text(roots) {
            Ok(saved) => saved,
            Err(why) => {
                st.stopped_attempt(&self.session.id, Step::Save, now, &why);
                return Err(why);
            }
        };
        self.saved = Some(saved.clone());
        self.arrived = Some(saved.clone());
        let basis = self.data.as_ref().map(|data| data.basis());
        let target = if self.import.is_none() {
            st.in_place_target(&self.session.id, Some(&account), self.source_tab)
        } else {
            None
        };
        if let (Some(tab), Some(basis)) = (target, basis) {
            let names = (self.name.clone(), name);
            let text = self.preview.text().to_owned();
            st.continue_in_place(tab, &self.session, names, &text, (saved, basis))
                .inspect_err(|why| st.stopped_attempt(&self.session.id, Step::Fresh, now, why))?;
            // Deleted once the tab has followed Claude Code to the new session (`in_place_done`).
            if let Some(job) = st.tabs.get_mut(tab).and_then(|t| t.in_place.as_mut()) {
                job.delete_original = self.delete_original;
                job.seen.source_digest = self.data.as_ref().and_then(|d| d.source_digest().cloned());
            }
            return Ok(());
        }
        // Native sources never delete or archive the original automatically; Claude-to-Claude keeps
        // main's behaviour using the pre-captured source digest from the exact read.
        let source_digest = self.data.as_ref().and_then(|d| d.source_digest().cloned());
        let delete_original = if self.session.is_native() {
            None
        } else {
            let original = basis.filter(|_| self.delete_original).map(crate::auto_handover::Stamp::covered_to);
            self.delete_original.then(|| (self.name.clone(), original))
        };
        st.open_handover_when_ready(
            now,
            compact_open::HandoverOpen {
                session: self.session.clone(),
                names: (self.name.clone(), name),
                account,
                text: self.preview.text().to_owned(),
                saved,
                agent: self.agent_name().map(str::to_owned),
                percent: None,
                json_once: self.json_wanted(),
                delete_original,
                expected_marks: None,
                coverage_basis: (!self.session.is_native()).then(|| basis.map(|b| (b, false))).flatten(),
                source_digest,
            },
        )
        .inspect_err(|why| st.stopped_attempt(&self.session.id, Step::Fresh, now, why))?;
        Ok(())
    }

    /// "In native agent": a new native tab in the session's folder, the handover its first message.
    /// Switch changes nothing about the original automatically (no archive, no deletion, no moved
    /// pin): both sessions are linked, and the original offers a plain "Archive" action once the
    /// destination has answered.
    fn open_in_native(&mut self, st: &mut AppState, target: Option<(String, String)>) -> Result<(), String> {
        st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())?;
        if let Some(why) = st.handover_continuing(&self.session.id) {
            return Err(why);
        }
        st.auto_give_way(&self.session.id);
        compact_open::validate_prompt(self.preview.text())?;
        let new_name = if self.new_name.text() == self.suggested_name {
            names::suggest(&self.name)
        } else {
            names::validate(self.new_name.text())?.to_owned()
        };
        if let Source::Real(roots) = &st.source {
            let saved = self.take_review_text(roots)?;
            self.saved = Some(saved.clone());
            self.arrived = Some(saved);
        }
        st.continue_in_native_target(&self.session, self.preview.text(), target, Some(&new_name), self.saved.clone())?;
        if !self.session.is_native() && self.delete_original {
            st.toast(NATIVE_KEEPS.into(), Instant::now());
        }
        Ok(())
    }

    /// "In Claude Desktop": copies the handover text to the clipboard and opens the Claude Desktop
    /// app as the chosen account (Claude Desktop has no CLI prompt flag for new chats; the user
    /// must paste the copied text). Returns `Ok(true)` when opened synchronously/demo, or
    /// `Ok(false)` when a Windows Desktop launch is pending so `take_desktop_job` settles it (B11).
    fn open_in_desktop(&mut self, st: &mut AppState, now: Instant) -> Result<bool, String> {
        // The clipboard holds the text of the opening that runs: it is not to be replaced.
        if st.desktop_job.is_some() {
            return Err("Claude Desktop is still opening. Wait until it has, then continue.".into());
        }
        st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())?;
        if let Some(why) = st.handover_continuing(&self.session.id) {
            return Err(why);
        }
        st.auto_give_way(&self.session.id);
        compact_open::validate_prompt(self.preview.text())?;
        let Some((slug, account_name)) = self.accounts.get(self.account).cloned() else {
            return Err("Choose an account.".into());
        };
        if let Source::Real(roots) = &st.source {
            let saved = self.take_review_text(roots)?;
            self.saved = Some(saved.clone());
            self.arrived = Some(saved);
        }
        copy_text(self.preview.text());
        if st.source.is_demo() {
            st.toast(
                format!(
                    "Demo: would open Claude Desktop as {account_name} — handover copied to clipboard; paste it into a new chat."
                ),
                now,
            );
            if self.delete_original {
                st.toast(DESKTOP_KEEPS.into(), now);
            }
            return Ok(true);
        }
        let launch = claude_switch_core::launch::open_desktop(&st.config, &slug).map_err(|e| e.to_string())?;
        let done = format!(
            "Opened Claude Desktop as {account_name} — handover copied to clipboard; paste it into a new chat."
        );
        match st.start_launch_outcome(now, &launch, None, Some(&slug), done, None) {
            Ok(crate::actions::LaunchOutcome::Started(_)) => {
                if let (Source::Real(roots), Some(saved)) = (&st.source, self.saved.as_deref()) {
                    compact::mark_opened(roots, saved);
                }
                if self.delete_original {
                    st.toast(DESKTOP_KEEPS.into(), now);
                }
                Ok(true)
            }
            Ok(crate::actions::LaunchOutcome::PendingDesktop) => {
                self.hand_to_desktop(st, &account_name);
                Ok(false)
            }
            Err(()) => Err("Could not open Claude Desktop.".to_owned()),
        }
    }

    /// The window waits for `AppState::desktop_job` to open Claude Desktop with this text.
    pub(crate) fn hand_to_desktop(&mut self, st: &mut AppState, account_name: &str) {
        self.review_busy = true;
        self.handed = Some(review::Handed {
            text: self.preview.text().to_owned(),
            name: self.new_name.text().to_owned(),
            saved: self.saved.clone(),
        });
        st.desktop_handover = Some(crate::actions::DesktopHandoverPending {
            saved: self.saved.clone(),
            delete_original: self.delete_original,
        });
        self.message = Some((
            format!(
                "Opening Claude Desktop as {account_name}… Handover copied to clipboard; paste it into a new chat."
            ),
            false,
        ));
    }

    /// The handover's file, saved marked unopened before it goes to Codex or ChatGPT so a
    /// refusal or crash leaves it offered at the next start and settling retires every earlier
    /// revision covered by this review.
    fn keep_for_elsewhere(&mut self, st: &mut AppState) -> Result<PathBuf, String> {
        if let Some(why) = st.handover_continuing(&self.session.id) {
            return Err(why);
        }
        st.auto_give_way(&self.session.id);
        compact_open::validate_prompt(self.preview.text())?;
        Ok(match &st.source {
            Source::Real(roots) => {
                let saved = self.take_review_text(roots)?;
                self.saved = Some(saved.clone());
                self.arrived = Some(saved.clone());
                saved
            }
            Source::Demo => PathBuf::from("demo-handover.md"),
        })
    }

    /// "In Codex CLI" / "In ChatGPT app": the original is never deleted here.
    /// Returns `true` when already opened synchronously (demo ChatGPT or demo Codex); `false`
    /// when a real opening was queued off the window thread (the review stays marked unopened
    /// until the shell accepts the ChatGPT link or the Codex tab attaches).
    fn open_elsewhere(&mut self, st: &mut AppState, now: Instant, chatgpt: bool) -> Result<bool, String> {
        st.verify_handover_source(self.source_tab, &self.session.id, self.source_version, self.session.is_native())?;
        let saved = self.keep_for_elsewhere(st)?;
        if chatgpt {
            let on_ok: Option<Box<dyn FnOnce() -> std::io::Result<()> + Send>> = match &st.source {
                Source::Real(roots) => {
                    let (roots, kept) = (roots.clone(), saved.clone());
                    Some(Box::new(move || {
                        compact::settle_opened(&roots, &kept).map_err(|e| {
                            std::io::Error::other(format!(
                                "ChatGPT was opened, but the handover could not be tidied up ({e}). Do not open it again; the saved handover is {}",
                                kept.display()
                            ))
                        })
                    }))
                }
                Source::Demo => None,
            };
            let (_, whole) = st.continue_in_chatgpt(&self.session, self.preview.text(), &saved, on_ok)?;
            let deferred = !st.source.is_demo();
            if deferred {
                // The worker's `on_ok` owns settling `saved` on acceptance; refusal leaves it
                // marked unopened on disk, so `compact_closed` must not discard it.
                self.arrived = None;
            }
            st.toast(crate::codex_open::chatgpt_toast(whole).into(), now);
            if self.delete_original {
                st.toast(ELSEWHERE_KEEPS.into(), now);
            }
            return Ok(!deferred);
        }
        match st.continue_in_codex(&self.session, self.preview.text(), &saved)? {
            crate::codex_open::CodexStart::Demo(_) => {
                if self.delete_original {
                    st.toast(ELSEWHERE_KEEPS.into(), now);
                }
                Ok(true)
            }
            crate::codex_open::CodexStart::Queued(opening_id) => {
                self.opening_codex = Some(opening_id);
                Ok(false)
            }
        }
    }

    /// The new session name takes the mouse only where a click would focus it.
    pub(crate) fn name_editable(&self) -> bool {
        self.phase == Phase::Preview && self.choice.is_none() && !self.review_busy
    }

    pub(crate) fn name_parts(&mut self) -> (&mut TextField, Option<FieldHit>) {
        (&mut self.new_name, self.name_hit)
    }

    /// The new name's box has the keyboard (keys go to it, as in `key`).
    pub(crate) fn name_has_keys(&self) -> bool {
        self.name_editable() && self.name_focused && !self.unfocused
    }

    pub(crate) fn focus_name(&mut self) {
        if self.name_editable() {
            self.focus_review(NAME_FIELD);
        }
    }

    /// False closes the dialog; the caller hands it to `AppState::compact_closed`, which keeps
    /// a handover being written, or a written one not acted on, and cancels anything else.
    pub fn click(&mut self, st: &mut AppState, now: Instant, id: u32, x: f32) -> bool {
        if self.acted
            || self.review_busy && id != CANCEL
            || self.settling(now) && matches!(id, OK | CODEX | CHATGPT | NATIVE | DESKTOP | DELETE_ORIGINAL | JSON_BOX)
        {
            return true;
        }
        if self.name_editable() && self.review_stops.contains(&id) {
            self.focus_review(id);
        }
        match id {
            CANCEL => return false,
            RESUME_REVIEW if self.phase == Phase::Setup && self.has_review => {
                self.phase = Phase::Preview;
                self.focus_review(EDITOR);
                self.message = None;
            }
            OK if matches!(self.phase, Phase::Setup | Phase::Consent) => {
                self.make(st, self.phase == Phase::Consent);
                if self.generating || self.acted {
                    return false;
                }
            }
            OK if self.phase == Phase::Preview && self.choice.is_none() => {
                let target = self.review_target();
                if self.queue_review(st, target) {
                    return true;
                }
                return self.execute_review(st, now, target);
            }
            NATIVE | DESKTOP | CODEX | CHATGPT if self.phase == Phase::Preview && self.choice.is_none() => {
                if (id == NATIVE && self.native)
                    || (id == DESKTOP && self.desktop)
                    || (id == CODEX && self.offers.codex)
                    || (id == CHATGPT && self.offers.chatgpt)
                {
                    if self.queue_review(st, id) {
                        return true;
                    }
                    return self.execute_review(st, now, id);
                }
            }
            CLAUDE_DESTINATION | NATIVE_DESTINATION | CODEX_DESTINATION if self.name_editable() => {
                self.select_destination(id);
            }
            SWITCH_APP if self.name_editable() && self.destination == CLAUDE_DESTINATION && self.desktop => {
                self.use_desktop = !self.use_desktop;
            }
            NATIVE_MODEL if self.name_editable() && self.destination == NATIVE_DESTINATION => {
                self.pick(Choice::NativeTarget, st);
            }
            BACK if self.choice.take().is_some() => {}
            BACK if matches!(self.phase, Phase::Consent | Phase::Preview) => {
                self.phase = Phase::Setup;
                self.preview.cancel();
                self.review_focus = None;
                self.name_focused = false;
                self.unfocused = false;
                self.message = None;
            }
            COPY if self.phase == Phase::Preview => {
                copy_text(self.preview.text());
                self.message = Some(("Handover copied.".into(), false));
            }
            SAVE if self.phase == Phase::Preview => self.export(st),
            MORE if self.phase == Phase::Preview => {
                if let Some(at) = self.more_at {
                    use mdshared_ui::menu::{Item, Menu};
                    let items = [("Copy", COPY), ("Save as…", SAVE)]
                        .into_iter()
                        .chain(self.offers.chatgpt.then_some(("In ChatGPT app", CHATGPT)))
                        .map(|(label, id)| Item::new(id, label))
                        .collect();
                    let menu = Menu::new(items, at.x, at.bottom(), false).around(at);
                    st.menu = Some((crate::state::MenuKind::HandoverMore, menu));
                }
            }
            DELETE_ORIGINAL
                if self.phase == Phase::Preview && self.choice.is_none() && self.claude_cli() && self.can_delete() =>
            {
                self.delete_original = !self.delete_original;
            }
            JSON_BOX if self.phase == Phase::Preview && self.choice.is_none() && self.json_enabled() => {
                self.json = !self.json;
            }
            REFRESH if self.phase == Phase::Setup && !self.compact_in_place => self.load(st, true),
            MODEL if self.phase == Phase::Setup && !self.compact_in_place && self.job.is_none() => {
                self.pick(Choice::Model, st)
            }
            ACCOUNT
                if matches!(self.phase, Phase::Setup | Phase::Preview)
                    && (self.compact_in_place || self.job.is_none()) =>
            {
                self.pick(Choice::Account, st);
            }
            AGENT if self.phase == Phase::Preview && self.claude_cli() => self.pick(Choice::Agent, st),
            NAME_FIELD if self.name_editable() => self.focus_name(),
            EDITOR if self.name_editable() => self.focus_review(EDITOR),
            EDITOR if self.phase == Phase::Setup && !self.compact_in_place => {
                self.review_focus = None;
                let px = self.edit_area.x;
                let py = self.edit_area.y;
                let col = ((x - px) / self.cell_width).round().max(0.0) as usize;
                let row = ((st.mouse.1 - py) / draw::LINE).floor().max(0.0) as usize;
                let byte = self.focus.row_byte(self.focus.scroll + row, col);
                self.focus.move_to(byte, false);
            }
            NEXT | PREV => {
                self.page(id == NEXT);
                if self.choice == Some(Choice::Agent) {
                    self.agent_focus = self.scroll;
                }
            }
            id if id >= OPTION && self.phase == Phase::History => {
                if let Some(path) = self.history.get((id - OPTION) as usize)
                    && let Err(e) =
                        crate::shell_open::open_file("Could not open that Markdown file", path, &["md"], None)
                {
                    self.error(format!("Could not open that Markdown file ({e})."));
                }
            }
            id if id >= OPTION => return self.choose(st, (id - OPTION) as usize),
            _ => {}
        }
        true
    }

    pub fn key(&mut self, k: &KeyName, mods: Mods, text: Option<&str>) -> Option<u32> {
        if self.settling(Instant::now()) {
            return None;
        }
        if self.review_busy {
            // It can be left while it opens; nothing else is taken until then.
            return (*k == KeyName::Escape).then_some(CANCEL);
        }
        if *k == KeyName::Escape {
            if self.choice.take().is_some() {
                return None;
            }
            return Some(if self.phase == Phase::Consent { BACK } else { CANCEL });
        }
        if self.choice == Some(Choice::Agent) {
            return self.agent_key(k);
        }
        if self.choice == Some(Choice::NativeTarget)
            || self.phase == Phase::Preview && self.choice == Some(Choice::Account)
        {
            return self.native_target_key(k);
        }
        if self.choice.is_some() || self.phase == Phase::History {
            match k {
                KeyName::PageUp | KeyName::Up => self.page(false),
                KeyName::PageDown | KeyName::Down => self.page(true),
                KeyName::Enter if self.choice.is_some() => return Some(OPTION + self.scroll as u32),
                _ => {}
            }
        } else if self.phase == Phase::Preview {
            return self.review_key(k, mods, text);
        } else if self.phase == Phase::Setup {
            return self.setup_key(k, mods, text);
        }
        None
    }

    /// Ctrl+Enter hands over. With a written review behind this step that would replace it, so
    /// there Tab goes from the focus box to Return to review and Hand over, and Enter presses them.
    fn setup_key(&mut self, k: &KeyName, mods: Mods, text: Option<&str>) -> Option<u32> {
        let idle = self.compact_in_place || self.job.is_none();
        // As the button: nothing while it is disabled (`make_blocked`).
        let can_write = self.compact_in_place || idle && self.make_blocked().is_none();
        let submit = *k == KeyName::Enter && mods.ctrl;
        if self.has_review && idle {
            if *k == KeyName::Tab && !mods.ctrl {
                let stops = &[EDITOR, RESUME_REVIEW, OK][usize::from(self.compact_in_place)..];
                let last = stops.len() - 1;
                let at = stops.iter().position(|&id| id == self.review_focus.unwrap_or(EDITOR));
                let next = match (at, mods.shift) {
                    (Some(i), false) => (i + 1) % stops.len(),
                    (Some(i), true) => (i + last) % stops.len(),
                    (None, false) => 0,
                    (None, true) => last,
                };
                self.review_focus = Some(stops[next]).filter(|&id| id != EDITOR);
                return None;
            }
            if let Some(id) = self.review_focus {
                let pressed = matches!(k, KeyName::Enter | KeyName::Space) && (id != OK || can_write);
                return pressed.then_some(id);
            }
            if submit {
                self.message = Some(("Press Tab to pick Return to review or Hand over.".into(), false));
                return None;
            }
        }
        if submit {
            return can_write.then_some(OK);
        }
        if idle && !self.compact_in_place {
            self.focus.key(k, mods, text);
        }
        None
    }

    pub fn text_input(&mut self, text: &str) {
        if self.review_busy || self.settling(Instant::now()) || self.choice.is_some() {
            return;
        }
        if self.name_has_keys() {
            self.new_name.insert(text);
        } else if self.summary_focused() {
            self.preview.insert(text);
        } else if self.phase == Phase::Setup
            && !self.compact_in_place
            && self.job.is_none()
            && self.review_focus.is_none()
        {
            self.focus.insert(text);
        }
    }

    fn page(&mut self, next: bool) {
        if next {
            self.scroll = (self.scroll + PAGE).min(self.count().saturating_sub(PAGE));
        } else {
            self.scroll = self.scroll.saturating_sub(PAGE);
        }
    }

    pub fn wheel(&mut self, dy: f32) {
        if self.choice.is_some() || self.phase == Phase::History {
            self.scroll = if dy > 0.0 {
                self.scroll.saturating_sub(1)
            } else {
                (self.scroll + 1).min(self.count().saturating_sub(PAGE))
            };
            if self.choice == Some(Choice::Agent) {
                self.agent_focus = self.agent_focus.clamp(self.scroll, self.scroll + PAGE - 1);
            } else if self.choice == Some(Choice::NativeTarget)
                || self.phase == Phase::Preview && self.choice == Some(Choice::Account)
            {
                let max_row = self.count().saturating_sub(1);
                self.native_target_focus =
                    self.native_target_focus.clamp(self.scroll, (self.scroll + PAGE - 1).min(max_row));
            }
        } else if self.phase == Phase::Setup {
            self.focus.wheel(dy);
        }
    }
}

/// The dialog's side of a handover written in the background (`handover_jobs`).
impl Compact {
    /// Makes this the Hand over of an imported session: the original (a copied file) is never
    /// deleted, and the summary is told the path pairs.
    pub(crate) fn set_import(&mut self, pairs: Vec<claude_switch_core::import::Pair>, windows: bool) {
        self.delete_original = false;
        self.in_place = false;
        self.compact_in_place = false;
        self.import = Some((pairs, windows));
        if self.picked.is_some() {
            self.tell_import();
        }
    }

    /// Adds the path pairs to the focus the summary is asked for, once.
    fn tell_import(&mut self) {
        let Some((pairs, windows)) = &self.import else { return };
        let note = claude_switch_core::import::prompt_note(pairs, *windows);
        if !self.focus.text.contains(&note) {
            let text = if self.focus.text.trim().is_empty() { note } else { format!("{}\n\n{note}", self.focus.text) };
            self.focus.set(text);
        }
    }

    pub(crate) fn title(&self) -> &str {
        &self.name
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session.id
    }

    pub(crate) fn generating(&self) -> bool {
        self.generating
    }

    /// A written handover not acted on: closing the review keeps it in the strip.
    pub(crate) fn parkable(&self) -> bool {
        self.has_review && !self.acted && !self.generating
    }

    /// A handover written by an earlier run and never opened, offered again as a review.
    pub(crate) fn unopened(st: &AppState, session: Session, text: String, file: PathBuf) -> Self {
        let mut this = Self::new(st, session, None);
        this.preview.set_text(&text);
        this.has_review = true;
        this.phase = Phase::Preview;
        this.saved = Some(file.clone());
        this.arrived = Some(file);
        this
    }

    /// The model's handover just arrived: saved at once, marked unopened, so a crash before
    /// Open or Keep loses nothing. A handover written again replaces the earlier unopened copy.
    fn keep_on_arrival(&mut self, st: &AppState) {
        let Source::Real(roots) = &st.source else { return };
        self.discard_pending_write(roots);
        match compact::save_unopened(roots, &self.session.id, self.preview.text()) {
            Ok(file) => {
                self.saved = Some(file.clone());
                if let Some(earlier) = self.arrived.replace(file) {
                    let _ = compact::discard_unopened(roots, &earlier);
                }
            }
            Err(e) => self.error(format!("Could not keep a copy of the handover: {e}. Open it before closing Switch.")),
        }
    }

    /// Opened (in the CLI, Codex or ChatGPT): the kept file is no longer offered at the
    /// next start, and the copy saved on arrival goes when what was opened was kept as another
    /// (edited) file.
    pub(crate) fn opened(&mut self, st: &AppState) {
        let Source::Real(roots) = &st.source else { return };
        // One that continues in its tab or in a newly opened tab stays marked until delivery is
        // confirmed (`continue_in_place` / `finish_launched_handovers`), not on this click.
        let pending_delivery = |saved: &PathBuf| {
            st.tabs.list.iter().any(|t| t.in_place.as_ref().is_some_and(|j| &j.saved == saved))
                || st.compact.launched.values().any(|j| j.saved.as_ref() == Some(saved))
                || st.compact.pending_native_handovers.values().any(|p| p.saved_doc.as_ref() == Some(saved))
        };
        if let Some(saved) = self.saved.as_ref().filter(|saved| !pending_delivery(saved)) {
            compact::mark_opened(roots, saved);
        }
        if let Some(arrived) = self.arrived.take()
            && self.saved.as_ref() != Some(&arrived)
        {
            let _ = compact::discard_unopened(roots, &arrived);
        }
    }

    pub(crate) fn take_opening_codex(&mut self) -> Option<u64> {
        self.opening_codex.take()
    }

    /// Background "In Codex CLI" failed: returns the dialog to review with the error so the user
    /// can retry or choose another target.
    pub(crate) fn codex_open_failed(&mut self, why: String) {
        self.codex_open_cancelled();
        self.error(why);
    }

    /// Background "In Codex CLI" did not attach (quitting or cancelled): makes the review parkable
    /// and retryable again without marking it opened.
    pub(crate) fn codex_open_cancelled(&mut self) {
        self.acted = false;
        self.opening_codex = None;
        self.phase = Phase::Preview;
        self.choice = None;
    }

    /// The review was discarded without opening it: the copy saved on arrival is deleted.
    pub(crate) fn discard_arrival(&mut self, st: &AppState) {
        if let Source::Real(roots) = &st.source {
            self.discard_pending_write(roots);
        }
        if let (Source::Real(roots), Some(arrived)) = (&st.source, self.arrived.take())
            && let Err(e) = compact::discard_unopened(roots, &arrived)
        {
            self.error(format!("Could not delete the saved handover: {e}"));
        }
    }

    /// The worker, if any, for the caller to cancel.
    pub(crate) fn take_work(&mut self) -> Option<Work> {
        self.generating = false;
        self.job.take()
    }

    fn settling(&self, now: Instant) -> bool {
        self.settle_until.is_some_and(|until| now < until)
    }

    /// What the background worker ended with, once it has: the review is ready (`Ok`) or the
    /// reason it is not.
    pub(crate) fn poll_generation(&mut self, st: &mut AppState) -> Option<Result<(), String>> {
        if !self.generating || self.job.as_ref()?.running() {
            return None;
        }
        let job = self.job.take()?;
        self.generating = false;
        let result = job.take().unwrap_or_else(|| Err("The handover worker stopped unexpectedly.".into()));
        self.apply(st, result);
        Some(match (self.phase, &self.message) {
            (Phase::Preview, _) => Ok(()),
            (_, Some((reason, true))) => Err(reason.clone()),
            _ => Err("The handover worker stopped unexpectedly.".into()),
        })
    }

    /// Shown again: rechecks where it continues, keeps the delete box as the user left it, and when it opened by itself (`settle_from`) lets keys settle first.
    pub(crate) fn reopened(&mut self, st: &AppState, settle_from: Option<Instant>) {
        // Refresh the source session's current effective folder if it moved while parked (B10).
        let current_cwd = st
            .marks
            .folder(&self.session.id)
            .map(PathBuf::from)
            .or_else(|| st.by_id.get(&self.session.id).map(|&i| st.sessions[i].cwd.clone()));
        if let Some(cwd) = current_cwd
            && !cwd.as_os_str().is_empty()
            && cwd != self.session.cwd
        {
            self.session.cwd = cwd;
            self.acted = false;
            if self.message.is_none() {
                self.message = Some((
                    format!(
                        "This session moved to {} while the review was parked. Review the folder before opening.",
                        self.session.cwd.display()
                    ),
                    false,
                ));
            }
        }
        self.check_in_place(st);
        if !st.source.is_demo() {
            if let Some(offers) = st.compact.offers {
                self.offers = offers;
            }
            self.desktop = cfg!(windows) && !st.desktop_missing();
        }
        let picked = self.native_label(self.native_targets.at).map(|(name, _)| name);
        let stays = self.native_targets.refresh(&st.config.native_agent.endpoints);
        self.native = !self.native_targets.list.is_empty();
        // Continue would send the summary to another model than the one picked: say so.
        if self.destination == NATIVE_DESTINATION
            && !stays
            && let Some(gone) = picked
        {
            let now = self.native_label(self.native_targets.at).map_or_else(|| "Claude".into(), |(name, _)| name);
            let said = format!("{gone} is not available now. {now} is selected.");
            match &mut self.message {
                Some((text, _)) => *text = format!("{said} {text}"),
                None => self.message = Some((said, false)),
            }
        }
        self.refresh_paid(st);
        self.choice = None;
        self.settle_until = settle_from.map(|at| at + crate::handover_jobs::SETTLE);
        if self.has_review && self.phase != Phase::Setup {
            self.phase = Phase::Preview;
        }
        if !self.destination_available(self.destination) {
            self.destination = CLAUDE_DESTINATION;
        }
        self.review_focus = None;
        self.unfocused = settle_from.is_some();
        if self.unfocused {
            self.name_focused = false;
        }
    }

    /// Whether typing goes into the editor or the name field.
    #[cfg(test)]
    pub(crate) fn editor_focused(&self) -> bool {
        !self.unfocused
    }

    /// The written review, when there is one, instead of the step it was left from.
    pub(crate) fn back_to_review(&mut self) {
        if self.has_review && self.phase != Phase::Preview {
            self.phase = Phase::Preview;
        }
    }

    /// A failed background handover shown again: the setup step with the reason.
    pub(crate) fn failed(&mut self, reason: String) {
        self.phase = Phase::Setup;
        self.error(reason);
    }

    /// Starts writing again with the same choices. False when it did not start (it needs
    /// consent again, or the reason is in the dialog).
    pub(crate) fn retry(&mut self, st: &mut AppState) -> bool {
        self.phase = Phase::Setup;
        self.message = None;
        self.make(st, false);
        self.generating
    }
}

#[cfg(test)]
impl Compact {
    pub(crate) fn is_review(&self) -> bool {
        self.phase == Phase::Preview
    }

    pub(crate) fn preview_text(&self) -> &str {
        self.preview.text()
    }

    pub(crate) fn account_slug(&self) -> Option<&str> {
        self.accounts.get(self.account).map(|a| a.0.as_str())
    }

    pub(crate) fn is_compact_in_place(&self) -> bool {
        self.compact_in_place
    }

    pub(crate) fn choose_account_for_test(&mut self, st: &mut AppState, i: usize) {
        self.pick(Choice::Account, st);
        self.choose(st, i);
    }

    pub(crate) fn select_model_for_test(&mut self, i: usize) {
        self.model = i;
    }

    pub(crate) fn settle_now(&mut self) {
        self.settle_until = None;
    }

    pub(crate) fn edit_for_test(&mut self, text: &str) {
        let end = self.preview.text().len();
        self.preview.select_range(end..end);
        self.preview.insert(text);
    }

    pub(crate) fn enter_preview_for_test(&mut self, text: String) {
        self.preview.set_text(&text);
        self.has_review = true;
        self.phase = Phase::Preview;
        self.choice = None;
    }

    /// A worker standing in for the model: it returns what `gate` sends, or ends when cancelled.
    pub(crate) fn start_test_generation(
        &mut self,
        wake: impl Fn() + Send + Sync + 'static,
        gate: mpsc::Receiver<Result<String, String>>,
    ) {
        self.job = Job::start(wake, move |cancel, _| {
            loop {
                match gate.recv_timeout(std::time::Duration::from_millis(5)) {
                    Ok(result) => return result.map(Update::Preview),
                    Err(mpsc::RecvTimeoutError::Timeout) if !cancel.cancelled() => {}
                    Err(_) => return Err("Canceled.".into()),
                }
            }
        })
        .ok();
        self.generating = self.job.is_some();
    }
}

impl Compact {
    pub(crate) fn error_message(&self) -> Option<&str> {
        self.message.as_ref().filter(|(_, err)| *err).map(|(m, _)| m.as_str())
    }

    /// The focus box's label: which focus it holds.
    pub(super) fn focus_label(&self) -> String {
        match &self.picked {
            None => "Focus (optional)".into(),
            Some((_, text)) if *text != self.focus.text => "Focus: your own".into(),
            Some((None, _)) => "Focus: your own, from the session's /compact".into(),
            Some((Some(kind), _)) => {
                format!("Focus: {}, picked for this session (edit or replace it)", kind.label().to_lowercase())
            }
        }
    }
}

fn demo_text(name: &str) -> String {
    format!(
        "## Goal\n\n> Find why a clean release build takes four minutes.\n\n\
         ## Where it stands\n\n> Compared the clean and warm builds. Most time is in dependency compilation.\n\n\
         ## In flight and promised\n\n> None.\n\n\
         ## Decisions and why\n\n> Use a separate target directory so a clean timing cannot disturb an existing build.\n\n\
         ## Standing instructions from the user\n\n> Keep the toolkit unchanged.\n\n\
         ## Open items\n\n> Repeat the timing after disabling the optional feature.\n\n\
         ## Not verified\n\n> Timing on a second machine.\n\n\
         ## Files\n\n- docs/build-notes.md (2)\n\n\
         ## Source session\n\nName: {name}\nID: demo\nFolder: C:\\demo\\trail-planner\nBranch: main\n\
         Transcript: C:\\demo\\trail-planner.jsonl\n\nLook up further details in the original transcript.\n\n\
         ## Latest task list\n\nPossibly stale: as the session last wrote it.\n\n- [pending] Repeat the feature comparison\n\n\
         ## Last 15 shell commands\n\n    cargo build --release --timings\n\n\
         ## User prompts (verbatim)\n\n### 2026-11-26T09:00:00Z\n\n```\nCompare a clean build with an incremental build and report the timings.\n```\n\n\
         ## Last 6 turns (assistant text only)\n\n```\nThe warm run does not reproduce the delay.\n```\n"
    )
}

#[cfg(test)]
mod tests;
