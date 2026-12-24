//! Last-run terminal tabs: identifiers only, never commands, names, or screen contents.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::accounts::LiveUuid;
use claude_switch_core::{App, Launch, Refusal, Running, Session, sessions::folder_key};
use mdshared_app::job::Job;
use serde_json::{Value, json};

use crate::dialogs::{Dialog, Pending};
use crate::native_chat_tab::NativeMode;
use crate::opencode_chat::types::{DraftText, PromptText, SessionTarget};
use crate::source::Source;
use crate::state::AppState;
use crate::tabs::{NewTab, SESSIONS, Tabs};
use crate::term::Term;
use crate::view::chat::Draft;
use crate::winfile::RestoreTabs;

const TOAST_PREFIX: &str = "Tabs not reopened: ";
/// Why a row could not be reopened, when `keep_draft` has to tell these two apart.
const GONE: &str = "session is gone";
const ALREADY_OPEN: &str = "already open in a tab";
const NO_PANE: &str = "the tab has no message box";

#[cfg(test)]
thread_local! {
    /// How many of the next reads of the saved tabs fail on purpose (tests).
    pub(crate) static READ_FAILS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
const UNREAD_TITLE: &str = "Could not read saved terminal tabs";

#[path = "resume_tabs_autosave.rs"]
mod autosave;
#[path = "resume_tabs_disk.rs"]
mod disk;
#[path = "resume_tabs_draw.rs"]
mod drawing;
#[cfg(test)]
#[path = "resume_tabs_identity_tests.rs"]
mod identity_tests;
#[path = "resume_tabs_offer.rs"]
mod offer;
#[path = "resume_tabs_ownership.rs"]
mod ownership;
#[path = "resume_tabs_pictures.rs"]
mod pictures;
#[path = "resume_tabs_process.rs"]
pub(crate) mod process;
#[path = "resume_tabs_restart.rs"]
pub(crate) mod restart;
#[path = "resume_tabs_side.rs"]
mod side;
pub use autosave::{Autosave, REREAD, TAKE_OVER};
pub use drawing::draw_toasts;

/// Saved state of a native OpenCode chat tab.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct OpenCodeChatRow {
    requests: crate::attention::RequestMarks,
    session: Option<String>,
    planned_session: Option<String>,
    project: Option<String>,
    draft: Option<DraftText>,
    unsent: Vec<crate::opencode_chat::types::Unsent>,
}

/// Combine native window snapshots before dropping any duplicate session rows.
pub(crate) fn merge_native_work(kept: &mut Entry, other: &mut Entry) {
    kept.active |= other.active;
    if other.native_has_history == Some(true)
        || (kept.native_has_history.is_none() && other.native_has_history.is_some())
    {
        kept.native_has_history = other.native_has_history;
    }
    if kept.native_history_file.is_none() {
        kept.native_history_file = other.native_history_file.take();
    }
    // Never lend `other.native_folder_id` to `kept`'s saved permissions: a folder identity is
    // bound only to the grants captured alongside it; if `kept` lacks one, its grants stay off.
    for (key, seen) in std::mem::take(&mut other.native_requests) {
        kept.native_requests.entry(key).and_modify(|old| *old |= seen).or_insert(seen);
    }
    let Some(mut incoming) = other.opencode_chat.take() else { return };
    let Some(work) = &mut kept.opencode_chat else {
        kept.opencode_chat = Some(incoming);
        return;
    };
    for mut message in incoming.unsent.drain(..) {
        if let Some(existing) = work.unsent.iter_mut().find(|u| u.id == message.id) {
            if existing.text == message.text {
                existing.cancelling |= message.cancelling;
                continue;
            }
            // Preserve differing copies of a message without reusing its submission id.
            let copy = format!("draft_copy_{}_", message.id);
            let named = copy.len() + 32 <= crate::opencode_chat_tab::MAX_ID_LEN;
            if named && work.unsent.iter().any(|u| u.id.starts_with(&copy) && u.text == message.text) {
                continue;
            }
            if !named && message.is_draft() {
                message = crate::opencode_chat::types::Unsent::draft(message.text);
            } else {
                let prefix = if named { &copy } else { "draft_copy_" };
                message.id = format!("{prefix}{}", crate::opencode_chat::new_session_id());
                message.cancelling = false;
            }
        }
        work.unsent.push(message);
    }
    if work.draft.is_none() {
        work.draft = incoming.draft;
    } else if let Some(draft) = incoming.draft
        && work.draft.as_ref().is_none_or(|kept| kept.prompt != draft.prompt)
        && !work.unsent.iter().any(|u| u.is_draft() && u.text == draft.prompt)
    {
        work.unsent.push(crate::opencode_chat::types::Unsent::draft(draft.prompt));
    }
}

/// Preserve OpenCode unsent messages in full without clipping text or dropping entries beyond a
/// count cap (limits are enforced before accepting new text or sends in the composer).
fn clean_oc_unsent(items: &[crate::opencode_chat::types::Unsent]) -> Vec<crate::opencode_chat::types::Unsent> {
    let mut out: Vec<crate::opencode_chat::types::Unsent> = Vec::new();
    let mut by_id: HashMap<&str, usize> = HashMap::new();
    for u in items {
        if !crate::opencode_chat_tab::valid_id(&u.id) || u.text.is_empty() {
            continue;
        }
        if let Some(&idx) = by_id.get(u.id.as_str()) {
            out[idx].cancelling |= u.cancelling;
        } else {
            by_id.insert(u.id.as_str(), out.len());
            out.push(u.clone());
        }
    }
    out
}

fn decode_oc_unsent(v: &Value, files: &pictures::Files) -> Vec<crate::opencode_chat::types::Unsent> {
    let mut out: Vec<crate::opencode_chat::types::Unsent> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for item in v.as_array().into_iter().flatten() {
        let Some(id) = item["id"].as_str().filter(|s| crate::opencode_chat_tab::valid_id(s)) else { continue };
        let mut text = PromptText::from_parts(item["text"].as_str().unwrap_or_default(), &item["metadata"]);
        text.handover = item["nativeHandover"] == true;
        pictures::resolve(&mut text, &item["files"], files);
        text.unavailable |= item["picturesUnavailable"] == true;
        if text.is_empty() {
            continue;
        }
        let cancelling = item["cancelling"].as_bool() == Some(true);
        if let Some(&idx) = by_id.get(id) {
            out[idx].cancelling |= cancelling;
        } else {
            by_id.insert(id.to_owned(), out.len());
            out.push(crate::opencode_chat::types::Unsent { id: id.to_owned(), text, cancelling });
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The session to resume. Empty for an OpenCode tab, and for a new conversation that had
    /// only a draft ([`Entry::fresh`]).
    id: String,
    account: String,
    pub(crate) cwd: PathBuf,
    pub(crate) active: bool,
    /// Saved chat view. For a parked OpenCode terminal, retry in the project picker.
    chat: Option<bool>,
    /// An OpenCode tab in `cwd` (`id` and `account` are empty).
    opencode: bool,
    /// When `Some`, this OpenCode row is a native chat tab (`"mode": "chat"`).
    opencode_chat: Option<OpenCodeChatRow>,
    /// When `Some`, this OpenCode terminal row was opened as a companion for that exact session
    /// (`"mode": "terminal"`, `"sessionID": ...`); offered on restart instead of auto-launched.
    opencode_companion: Option<String>,
    parked_chat: Option<OpenCodeChatRow>,
    /// The tab's panes when it was split (`panes::saved`).
    panes: Option<Value>,
    /// What the user typed into Chat's message box and did not send, with the files attached
    /// to it: put back in the box when the tab reopens, never sent by itself.
    draft: Option<Draft>,
    /// A `/rename` Claude Code was still to get for this session: (name, after a handover).
    rename: Option<(String, bool)>,
    /// In how many runs the row was offered and left unanswered while other tabs were opened
    /// (`offer`). A tab that is open is saved with none.
    offered: u8,
    /// Saved at the exit for a tab whose session was not verified in that save, only for the
    /// draft it held: the id is the one the tab was opened with or last verified as. Rows without
    /// the mark are verified (or, for a new conversation, have no session).
    unverified: bool,
    /// The engine the tab ran in (`stream_tab::SavedEngine`, docs/JSON-MODE.md "Settings"); a row
    /// without it follows the setting and its layout.
    engine: Option<crate::stream_tab::SavedEngine>,
    /// Expected `oauthAccount.accountUuid` for tabs opened automatically as the session's owner;
    /// `None` for explicit launches and older saved-tab entries.
    expected_owner: Option<String>,
    approval: Option<SavedApproval>,
    /// A folder chosen for a launch that has yet to start.
    /// `Some(true)` also remembers the replacement after a successful spawn.
    chosen_folder: Option<bool>,
    folder_default: Option<(PathBuf, App, bool)>,
    /// Per-tab automatic handover point override (`TabAuto::point`); `None` uses the setting.
    handover_point: Option<claude_switch_core::compact::HardPoint>,
    /// Per-tab "Where it continues" override (`TabAuto::continue_in`); `None` uses the setting.
    handover_continue_in: Option<claude_switch_core::compact::ContinueIn>,
    /// A native agent tab (`"kind": "native"`, `native_chat_tab`). Such a row is also marked
    /// `opencode`, so nothing of a Claude row (account, rename, drafts) applies to it, and it is
    /// routed before every OpenCode branch.
    pub(crate) native: Option<crate::native_chat_tab::NativeTab>,
    /// A native tab's questions and whether the user has seen each, so a restart does not call
    /// them new.
    pub(crate) native_requests: crate::attention::RequestMarks,
    /// Whether this saved native tab had an existing history file (`Some(false)` = demonstrably
    /// unwritten draft; `Some(true)` or `None` = had history / legacy snapshot, never recreate blank).
    pub(crate) native_has_history: Option<bool>,
    /// Exact history file path recorded when this native tab was saved.
    pub(crate) native_history_file: Option<PathBuf>,
    /// Filesystem folder identity (`permission_folder_key`) stored alongside `cwd` for saved grants.
    pub(crate) native_folder_id: Option<String>,
    /// A native row from before the modes: it opens in Open, which the window then says once.
    pub(crate) native_upgraded: bool,
}

type RestoreTarget = (String, String);

/// The exact resume authorized by Open, a saved row, or a running tab going to sleep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeApproval {
    pub(crate) session: String,
    pub(crate) source: Option<String>,
    pub(crate) account: String,
    pub(crate) owner: Option<String>,
    /// The transcript's indexed owner when this opening was authorized.
    pub(crate) transcript_owner: Option<String>,
    pub(crate) login: LiveUuid,
    /// The transcript owner for which the user explicitly accepted a fallback.
    pub(crate) fallback_for: Option<String>,
    /// The user picked this account by name for this session ("Open as…"). That is the yes to a
    /// copy of a session of another account; it holds only while the login stays the same one.
    pub(crate) chosen: bool,
    /// Bound to this tab's destination even after the fork process has started.
    pub(crate) account_copy: Option<Box<crate::account_copy::Requested>>,
}

impl ResumeApproval {
    fn matches(&self, session: &str, account: &str, owner: Option<&str>) -> bool {
        self.session == session && self.account == account && self.owner.as_deref() == owner
    }

    fn transcript(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.session)
    }

    pub(crate) fn copy_started(&mut self) {
        if self.source.take().is_some() {
            self.transcript_owner = None;
            self.fallback_for = None;
        }
    }

    pub(crate) fn follow_running_session(&mut self, session: &str, owner: Option<&str>) {
        if self.session != session {
            self.account_copy = None;
            self.session = session.into();
            self.transcript_owner = None;
            self.fallback_for = None;
            self.chosen = false;
        }
        if self.transcript_owner.is_none()
            && let (Some(owner), LiveUuid::Known(Some(login))) = (owner, &self.login)
            && owner == login
        {
            self.transcript_owner = Some(owner.into());
        }
    }

    pub(crate) fn for_copy(mut self, destination: &str) -> Self {
        self.source = Some(std::mem::replace(&mut self.session, destination.into()));
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SavedApproval {
    Approved(ResumeApproval),
    Withdrawn,
}

impl SavedApproval {
    fn of(tab: &crate::tabs::Tab, session: &str, account: &str) -> Option<Self> {
        if tab.resume_withdrawn {
            return Some(Self::Withdrawn);
        }
        match &tab.resume_approval {
            Some(a) if a.matches(session, account, tab.expected_owner.as_deref()) && a.login != LiveUuid::Unknown => {
                Some(Self::Approved(a.clone()))
            }
            Some(_) => Some(Self::Withdrawn),
            None => tab.waiting_to_resume().then_some(Self::Withdrawn),
        }
    }

    fn read(row: &Value, session: &str, account: &str, owner: Option<&str>) -> Option<Self> {
        let saved = row.get("resumeApproval")?;
        let nullable = |key| match saved.get(key)? {
            Value::Null => Some(None),
            Value::String(value) if !value.is_empty() => Some(Some(value.clone())),
            _ => None,
        };
        let approval = || {
            let mut approval = ResumeApproval {
                session: session.into(),
                source: match saved.get("sourceSession") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.as_str().filter(|id| valid_id(id) && *id != session)?.to_owned()),
                },
                account: account.into(),
                owner: owner.map(str::to_owned),
                transcript_owner: nullable("transcriptOwner")?,
                login: LiveUuid::Known(nullable("login")?),
                fallback_for: nullable("fallbackFor")?,
                chosen: saved.get("chosen") == Some(&Value::Bool(true)),
                account_copy: None,
            };
            approval.account_copy =
                crate::account_copy::Requested::read(&saved["accountCopy"], &approval).map(Box::new);
            Some(approval)
        };
        Some(approval().map_or(Self::Withdrawn, Self::Approved))
    }

    fn json(&self) -> Value {
        if let Self::Approved(approval) = self
            && let LiveUuid::Known(login) = &approval.login
        {
            let mut saved = json!({"login": login, "transcriptOwner": approval.transcript_owner,
                "fallbackFor": approval.fallback_for, "sourceSession": approval.source});
            if approval.chosen {
                saved["chosen"] = true.into();
            }
            if let Some(request) = &approval.account_copy {
                saved["accountCopy"] = request.saved();
            }
            return saved;
        }
        Value::String("withdrawn".into())
    }
}

struct RestoreApproval {
    expected_owner: Option<String>,
    saved: Option<SavedApproval>,
    approval: ResumeApproval,
}

impl RestoreApproval {
    fn for_entry(entry: &Entry, approval: ResumeApproval) -> Self {
        Self { expected_owner: entry.expected_owner.clone(), saved: entry.approval.clone(), approval }
    }

    fn matches(&self, entry: &Entry) -> bool {
        self.expected_owner == entry.expected_owner && self.saved == entry.approval
    }
}

/// Keep the saved row in its tab through lookup, retry or a terminal-to-chat picker.
pub(crate) struct PendingTerminal {
    row: Entry,
    // A verified candidate is not launch history. Keep its project across rechecks.
    candidate: Option<SessionTarget>,
}

#[derive(Clone)]
pub(crate) struct VerifiedTerminal {
    session: Option<SessionTarget>,
    expires: Instant,
    automatic: bool,
}
type LookupResult = Result<VerifiedTerminal, &'static str>;

pub(crate) enum TerminalLookup {
    Running(Job<LookupResult>),
    Ready(LookupResult),
    Confirm,
    Retry,
    /// A chat retry never authorizes a terminal launch.
    Chat,
}

enum RestorePause {
    Version(Box<Entry>, crate::cc_update::own::VerificationPending),
    Records(Job<()>),
}

impl RestorePause {
    fn ready(&self) -> bool {
        match self {
            Self::Version(_, probe) => probe.finished(),
            Self::Records(job) => job.take().is_some() || !job.running(),
        }
    }
}

/// How long an ended tab stays in the saves made while the window runs: long enough for the
/// shutdown of Windows, which ends the programs first and Switch a little later.
const ENDED_KEPT: std::time::Duration = std::time::Duration::from_secs(60);

/// Attached files saved with one draft.
const DRAFT_FILES_MAX: usize = 64;
/// Drafts waiting apart saved with one tab (`Draft::unsent`).
const DRAFT_UNSENT_MAX: usize = 32;

/// Preserve the text exactly; only bounded, absolute UTF-8 file references are portable.
fn bounded(draft: &Draft) -> Option<Draft> {
    let files: Vec<PathBuf> = draft
        .files
        .iter()
        .filter(|f| f.is_absolute() && f.to_str().is_some_and(|s| s.len() <= 4096))
        .take(DRAFT_FILES_MAX)
        .cloned()
        .collect();
    let unsent: Vec<Draft> = draft
        .unsent
        .iter()
        .filter_map(|d| bounded(&Draft { unsent: Vec::new(), ..d.clone() }))
        .take(DRAFT_UNSENT_MAX)
        .collect();
    (!draft.text.is_empty() || !files.is_empty() || draft.shell || !unsent.is_empty()).then(|| Draft {
        text: draft.text.clone(),
        files,
        shell: draft.shell,
        unsent,
    })
}

fn draft_of(row: &Value) -> Option<Draft> {
    bounded(&draft_value(row.get("draft")?))
}

fn draft_value(draft: &Value) -> Draft {
    let files = draft["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(PathBuf::from);
    Draft {
        text: draft["text"].as_str().unwrap_or_default().to_owned(),
        files: files.collect(),
        shell: draft["shell"].as_bool().unwrap_or(false),
        // Older builds wrote none, and ignore the key.
        unsent: draft["unsent"].as_array().into_iter().flatten().map(draft_value).collect(),
    }
}

fn draft_json(d: &Draft) -> Value {
    let files: Vec<&str> = d.files.iter().filter_map(|f| f.to_str()).collect();
    let mut v = json!({"text": d.text, "files": files, "shell": d.shell});
    if !d.unsent.is_empty() {
        v["unsent"] = Value::Array(d.unsent.iter().map(draft_json).collect());
    }
    v
}

fn rename_from(row: &Value) -> Option<(String, bool)> {
    let rename = row.get("rename")?;
    let name = rename["name"].as_str().filter(|n| !n.trim().is_empty() && n.len() <= 1024)?;
    Some((name.to_owned(), rename["afterHandover"].as_bool().unwrap_or(false)))
}

/// The `/rename` a tab still waits to send for the session it is saved as.
fn rename_of(t: &crate::tabs::Tab, id: &str) -> Option<(String, bool)> {
    let rename = t.cli_rename.as_ref().filter(|r| r.session.eq_ignore_ascii_case(id))?;
    Some((rename.name.clone(), rename.after_handover))
}

#[derive(Default)]
pub struct Restore {
    /// Another Claude Switch window holds the handover channel: that one restores the saved tabs.
    pub second_window: bool,
    /// An explicit update restart reopens the saved tabs once, independent of the usual setting.
    pub(crate) after_update: bool,
    /// This process was started by an update restart and has not reopened its rows yet: it alone
    /// may take the first window's place while the restart marker stands (`restart`).
    pub(crate) restarted: bool,
    pub save_failed: bool,
    pub(crate) private_save_failed: bool,
    pub window_save_failed: bool,
    baseline: Option<String>,
    pictures: pictures::Files,
    pending: VecDeque<Entry>,
    /// Explicit choice for OpenCode sessions in this reopen batch, including across pauses.
    opencode_choice: Option<bool>,
    automatic: bool,
    /// Only launches in this batch count as duplicates. Older terminals can switch sessions.
    opencode_batch: u64,
    #[cfg(test)]
    test_opencode_registration: Option<PathBuf>,
    #[cfg(test)]
    test_opencode_budget: Option<std::time::Duration>,
    waiting: Option<Entry>,
    pause: Option<RestorePause>,
    profile_wait: bool,
    /// A terminal restore batch skips private executables whose verification timed out.
    pub(crate) timed_out_programs: HashSet<PathBuf>,
    /// The exact login and owner offered in the outstanding restore question.
    offered_approval: Option<ResumeApproval>,
    /// The binding selected for each saved session/account while its opening can pause.
    approved: HashMap<RestoreTarget, RestoreApproval>,
    /// A running-record check already got its off-thread settling pass for this target.
    settled: HashSet<RestoreTarget>,
    /// Rows that could not be reopened, or whose drafts could not be put back. Saved beside the
    /// open tabs until they reopen or the offer is dismissed.
    kept: Vec<Entry>,
    /// Expired drafts and failed saved tabs. Only an explicit recovery request opens them.
    deferred: VecDeque<Entry>,
    /// Exact orphan rows already handled while the main snapshot was unreadable.
    answered_unread: HashSet<String>,
    failures: Vec<String>,
    pub(crate) active: Option<u64>,
    initial: Option<u64>,
    started: bool,
    verified_owners: HashSet<(u64, String)>,
    pub(crate) external_owners: ownership::PendingOwners,
    /// The last process list the running poll read off the window's thread (`identify_tabs`).
    pub(crate) processes: Option<process::Snapshot>,
}

impl Restore {
    #[cfg(test)]
    pub(crate) fn kept_native_drafts(&self) -> Vec<(String, Option<String>)> {
        self.kept
            .iter()
            .chain(&self.deferred)
            .filter_map(|e| {
                let sid = e.native.as_ref()?.session.clone();
                let draft = e.opencode_chat.as_ref().and_then(|c| c.draft.as_ref()).map(|d| d.prompt.full.clone());
                Some((sid, draft))
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn clear_kept_and_deferred(&mut self) {
        self.kept.clear();
        self.deferred.clear();
    }
    /// Every non-empty session id currently held by pending, waiting, paused, kept, or deferred
    /// restore requests, so background cleanup never deletes a transcript waiting to be restored.
    pub(crate) fn protected_session_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for entry in self
            .pending
            .iter()
            .chain(self.waiting.iter())
            .chain(self.paused_row())
            .chain(self.kept.iter())
            .chain(self.deferred.iter())
        {
            if !entry.id.is_empty() {
                ids.push(entry.id.clone());
            }
        }
        ids
    }
}

fn valid_id(id: &str) -> bool {
    claude_switch_core::launch::validate_session_id(id).is_ok()
}

impl Entry {
    fn target(&self) -> RestoreTarget {
        (self.id.clone(), self.account.clone())
    }

    fn detach_session(&mut self) {
        self.id.clear();
        self.rename = None;
        self.unverified = false;
        self.expected_owner = None;
        self.approval = None;
        self.chosen_folder = None;
        self.folder_default = None;
    }

    fn answer_key(&self) -> String {
        encode([Entry { active: false, offered: 0, ..self.clone() }])
    }
    /// A Claude tab whose conversation had not started (no session to resume) and whose message
    /// box held a draft: it reopens as a new session in its folder with the draft in the box.
    fn fresh(&self) -> bool {
        self.id.is_empty() && !self.opencode
    }

    fn opencode(cwd: PathBuf, active: bool) -> Self {
        Self {
            id: String::new(),
            account: String::new(),
            cwd,
            active,
            chat: None,
            opencode: true,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        }
    }

    fn native(
        cwd: PathBuf,
        active: bool,
        native: crate::native_chat_tab::NativeTab,
        requests: crate::attention::RequestMarks,
        offered: u8,
    ) -> Self {
        Self { native: Some(native), native_requests: requests, offered, ..Self::opencode(cwd, active) }
    }

    /// Updates a saved native row's draft and unsent messages to match the live composer state
    /// captured before handling an opening outcome (B3). Clears `opencode_chat` when both are
    /// empty so an intentionally emptied draft stays empty.
    pub(crate) fn set_native_work(
        &mut self,
        draft: Option<DraftText>,
        unsent: Vec<crate::opencode_chat::types::Unsent>,
    ) {
        let draft = draft.filter(DraftText::has_content);
        if draft.is_none() && unsent.is_empty() {
            self.opencode_chat = None;
            return;
        }
        let mut chat = self.opencode_chat.take().unwrap_or_default();
        chat.draft = draft;
        chat.unsent = unsent;
        self.opencode_chat = Some(chat);
    }

    /// Builds a recovery entry for a non-restore open/move that accumulated text or attachments
    /// while "Opening" was displayed before failing or being cancelled (B3).
    pub(crate) fn native_draft_recovery(
        cwd: PathBuf,
        session: String,
        file: Option<PathBuf>,
        template: Option<crate::native_chat_tab::NativeTab>,
        draft: Option<DraftText>,
        unsent: Vec<crate::opencode_chat::types::Unsent>,
    ) -> Self {
        let native = template.unwrap_or(crate::native_chat_tab::NativeTab {
            scheduled: None,
            session,
            endpoint: String::new(),
            model: String::new(),
            mode: NativeMode::NEW_TAB,
            effort: None,
            network: false,
        });
        let mut entry = Self::native(cwd.clone(), false, native, Default::default(), 0);
        entry.native_has_history = Some(true);
        entry.native_history_file = file;
        entry.native_folder_id = claude_switch_core::config::permission_folder_key(&cwd);
        entry.set_native_work(draft, unsent);
        entry
    }

    fn opencode_chat(cwd: PathBuf, active: bool, chat: OpenCodeChatRow, offered: u8) -> Self {
        Self { opencode_chat: Some(chat), offered, ..Self::opencode(cwd, active) }
    }

    fn parked(&self) -> Option<(crate::opencode_chat::types::Attach, Option<DraftText>)> {
        self.parked_chat.as_ref().map(|oc| self.chat_work(oc))
    }

    fn saved_chat(&self) -> Option<(crate::opencode_chat::types::Attach, Option<DraftText>)> {
        self.opencode_chat.as_ref().map(|oc| self.chat_work(oc))
    }

    fn chat_work(&self, oc: &OpenCodeChatRow) -> (crate::opencode_chat::types::Attach, Option<DraftText>) {
        (
            crate::opencode_chat::types::Attach {
                folder: self.cwd.clone(),
                session: oc.session.clone(),
                planned_session: oc.planned_session.clone(),
                project: oc.project.clone(),
                unsent: oc.unsent.clone(),
            },
            oc.draft.clone(),
        )
    }

    /// True when any saved draft or held message on this row had a picture that failed or timed out.
    pub(crate) fn has_unavailable_picture(&self) -> bool {
        self.opencode_chat.as_ref().is_some_and(|c| {
            c.draft.as_ref().is_some_and(|d| d.prompt.unavailable) || c.unsent.iter().any(|u| u.text.unavailable)
        })
    }

    fn saved_opencode_id(&self) -> Option<&str> {
        self.opencode_chat
            .as_ref()
            .and_then(|c| c.session.as_deref().or(c.planned_session.as_deref()))
            .or(self.opencode_companion.as_deref())
    }

    fn reopens_in_chat(&self, choice: Option<bool>) -> bool {
        if self.opencode_chat.is_some() {
            choice != Some(false) || !self.can_choose_opencode_mode()
        } else {
            self.opencode && self.native.is_none() && choice.or(self.chat).unwrap_or(false)
        }
    }

    /// A draft, pending send or unconfirmed session id belongs in its native pane.
    fn can_choose_opencode_mode(&self) -> bool {
        self.opencode
            && self.native.is_none()
            && self.opencode_chat.as_ref().is_none_or(|oc| oc.session.is_some() && !self.has_saved_draft())
    }

    fn has_saved_draft(&self) -> bool {
        self.draft.is_some()
            || self.opencode_chat.iter().chain(&self.parked_chat).any(|oc| oc.draft.is_some() || !oc.unsent.is_empty())
    }
}

/// In how many runs a row was offered and not answered (`Entry::offered`).
fn offered_of(row: &Value) -> u8 {
    row["offered"].as_u64().map_or(0, |n| u8::try_from(n).unwrap_or(u8::MAX))
}

/// A row's panes: only an object (older builds write none; anything else is dropped).
fn panes_of(row: &Value) -> Option<Value> {
    row.get("panes").filter(|v| v.is_object()).cloned()
}

fn folder_default_of(row: &Value) -> Option<(PathBuf, App, bool)> {
    let value = row.get("folderDefault")?;
    let folder = PathBuf::from(value["folder"].as_str()?);
    let app = match value["app"].as_str()? {
        "cli" => App::Cli,
        "desktop" => App::Desktop,
        _ => return None,
    };
    folder.is_absolute().then_some((folder, app, value["byOwner"].as_bool()?))
}

impl crate::tabs::Tab {
    // A pending lookup holds launch metadata only. The same parked work is
    // visible to close prompts, switching and persistence throughout restore.
    fn reserve_terminal(&mut self, mut row: Entry, candidate: Option<SessionTarget>) {
        self.parked_chat = row.parked();
        // Startup can explicitly reopen a native chat as a terminal. Keep
        // the original chat session with its acknowledgements across lookup.
        if self.parked_chat.is_none() && row.opencode_chat.as_ref().is_some_and(|chat| !chat.requests.is_empty()) {
            self.parked_chat = row.saved_chat();
        }
        if let Some(chat) = row.parked_chat.as_ref().or(row.opencode_chat.as_ref()) {
            self.attention.restore_requests(chat.requests.clone());
        }
        row.parked_chat = None;
        self.pending_opencode = Some(Box::new(PendingTerminal { row, candidate }));
    }

    /// An earlier verified row keeps its place while it waits for confirmation.
    fn reserves_session(&self, sid: &str, other: &Self) -> bool {
        if self.is_opencode_chat() || self.opencode_batch != other.opencode_batch {
            return false;
        }
        match self.opencode_lookup {
            None => self.opencode_companion.as_deref() == Some(sid),
            Some(TerminalLookup::Confirm) if self.id < other.id => {
                self.pending_opencode.as_ref().and_then(|p| p.candidate.as_ref()).is_some_and(|c| c.id == sid)
            }
            _ => false,
        }
    }

    fn pending_terminal_row(&self) -> Option<Entry> {
        let mut row = self.pending_opencode.as_ref()?.row.clone();
        row.parked_chat = self.parked_work().map(|work| parked_row(work, &self.attention));
        if row.parked_chat.is_some() {
            row.chat =
                (matches!(self.opencode_lookup, Some(TerminalLookup::Chat)) || self.flipping.is_some()).then_some(true);
        }
        if row.parked_chat.is_some()
            && let Some(chat) = row.opencode_chat.take()
        {
            row.opencode_companion = chat.session;
        }
        Some(row)
    }
}

fn parked_row(
    (a, draft): (crate::opencode_chat::types::Attach, Option<DraftText>),
    attention: &crate::attention::TabAttention,
) -> OpenCodeChatRow {
    OpenCodeChatRow {
        requests: attention.request_marks(),
        session: a.session,
        planned_session: a.planned_session,
        project: a.project,
        draft,
        unsent: a.unsent,
    }
}

fn read_chat(row: &Value, files: &pictures::Files) -> OpenCodeChatRow {
    let session = row["sessionID"].as_str().filter(|s| crate::opencode_chat_tab::valid_id(s)).map(str::to_owned);
    let planned_session = if session.is_some() {
        None
    } else {
        row["plannedSessionID"].as_str().filter(|s| crate::opencode_chat_tab::valid_id(s)).map(str::to_owned)
    };
    let project = row["projectID"].as_str().filter(|s| crate::opencode_chat_tab::valid_id(s)).map(str::to_owned);
    let draft = row["draft"].as_str().and_then(|s| {
        let mut prompt = PromptText::from_parts(s, &row["draftMetadata"]);
        pictures::resolve(&mut prompt, &row["draftFiles"], files);
        prompt.unavailable |= row["draftPicturesUnavailable"] == true;
        if prompt.is_empty() {
            return None;
        }
        let shown = row["draftRevealed"]
            .as_array()
            .filter(|ranges| ranges.len() <= s.len())
            .and_then(|ranges| ranges.iter().map(|r| serde_json::from_value(r.clone()).ok()).collect())
            .unwrap_or_default();
        Some(DraftText { prompt, shown })
    });
    let unsent = decode_oc_unsent(&row["unsent"], files);
    let requests = read_requests(row);
    OpenCodeChatRow { requests, session, planned_session, project, draft, unsent }
}

/// A row's questions and whether each was seen (`"requests"`).
fn read_requests(row: &Value) -> crate::attention::RequestMarks {
    row["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let id = |key: &str| r[key].as_str().filter(|s| crate::opencode_chat_tab::valid_id(s)).map(str::to_owned);
            Some(((id("sessionID")?, id("id")?, r["form"].as_bool()?), r["seen"].as_bool()?))
        })
        .collect()
}

fn write_requests(obj: &mut Value, requests: &crate::attention::RequestMarks) {
    if !requests.is_empty() {
        obj["requests"] = Value::Array(
            requests
                .iter()
                .map(|((session, id, form), seen)| json!({"sessionID":session,"id":id,"form":form,"seen":seen}))
                .collect(),
        );
    }
}

fn write_chat(obj: &mut Value, oc: &OpenCodeChatRow, files: &mut pictures::Files) {
    write_requests(obj, &oc.requests);
    if let Some(sid) = oc.session.as_deref().filter(|s| crate::opencode_chat_tab::valid_id(s)) {
        obj["sessionID"] = json!(sid);
    } else if let Some(psid) = oc.planned_session.as_deref().filter(|s| crate::opencode_chat_tab::valid_id(s)) {
        obj["plannedSessionID"] = json!(psid);
    }
    if let Some(pid) = oc.project.as_deref().filter(|s| crate::opencode_chat_tab::valid_id(s)) {
        obj["projectID"] = json!(pid);
    }
    if let Some(text) = oc.draft.as_ref().filter(|s| !s.is_empty()) {
        obj["draft"] = json!(text.prompt.full);
        if text.prompt.unavailable {
            obj["draftPicturesUnavailable"] = json!(true);
        }
        if !text.prompt.pictures.is_empty() {
            obj["draftFiles"] = pictures::references(&text.prompt.pictures, files);
        }
        if let Some(metadata) = text.prompt.metadata() {
            obj["draftMetadata"] = metadata;
        }
        if !text.shown.is_empty() {
            obj["draftRevealed"] = json!(text.shown);
        }
    }
    let unsent = clean_oc_unsent(&oc.unsent);
    if !unsent.is_empty() {
        obj["unsent"] = Value::Array(
            unsent
                .into_iter()
                .map(|u| {
                    let mut item = json!({"id":u.id,"text":u.text.full});
                    if u.text.handover {
                        item["nativeHandover"] = json!(true);
                    }
                    if u.text.unavailable {
                        item["picturesUnavailable"] = json!(true);
                    }
                    if let Some(metadata) = u.text.metadata() {
                        item["metadata"] = metadata;
                    }
                    if !u.text.pictures.is_empty() {
                        item["files"] = pictures::references(&u.text.pictures, files);
                    }
                    if u.cancelling {
                        item["cancelling"] = json!(true);
                    }
                    item
                })
                .collect(),
        );
    }
}
/// The rows the tabs would be saved as, as text, and the native tabs a saved text reopens.
#[cfg(test)]
pub(crate) fn saved_text(tabs: &Tabs) -> String {
    encode(rows(tabs, false))
}

#[cfg(test)]
pub(crate) fn native_rows(text: &str) -> Vec<(PathBuf, bool, crate::native_chat_tab::NativeTab)> {
    decode(text).into_iter().filter_map(|e| Some((e.cwd.clone(), e.active, e.native?))).collect()
}

/// Reopens the native rows of a saved text as a restore does.
#[cfg(test)]
pub(crate) fn restore_native_rows(st: &mut AppState, text: &str) {
    for entry in decode(text) {
        if let Some(native) = entry.native.clone() {
            st.restore_native(entry, native);
        }
    }
    st.drain_native_open_jobs();
}

#[cfg(test)]
pub(crate) fn native_resume_snapshot(tabs: &Tabs) -> impl FnOnce(&mut AppState) + use<> {
    let mut files = pictures::Files::new();
    let text = encode_with(rows(tabs, false), &mut files);
    move |st| {
        for entry in decode_with(&text, &files) {
            if let Some(native) = entry.native.clone() {
                st.restore_native(entry, native);
            }
        }
        st.drain_native_open_jobs();
    }
}

/// Captures `rows_to_save` through the real encoder (including picture files) and returns
/// `(encoded_json, restore_fn)` that decodes and restores ALL saved row kinds (native, OpenCode,
/// Claude) into a fresh `AppState` without hiding non-native rows.
#[cfg(test)]
pub(crate) fn save_and_restore_all_native_rows(st: &AppState) -> (String, impl FnOnce(&mut AppState) + use<>) {
    let mut files = pictures::Files::new();
    let all_rows = st.rows_to_save(st.own_tab_rows(false));
    let text = encode_with(all_rows, &mut files);
    let text_for_restore = text.clone();
    let restore = move |next: &mut AppState| {
        for entry in decode_with(&text_for_restore, &files) {
            if let Some(native) = entry.native.clone() {
                next.restore_native(entry, native);
            } else if entry.opencode {
                next.restore_opencode(entry);
            }
        }
        next.drain_native_open_jobs();
    };
    (text, restore)
}

#[cfg(test)]
pub(crate) fn decode_native_count(text: &str) -> usize {
    decode(text).into_iter().filter(|e| e.native.is_some()).count()
}

#[cfg(test)]
pub(crate) fn saved_tabs_path_for_test(source: &Source) -> Option<PathBuf> {
    path(source)
}

#[cfg(test)]
pub(crate) fn private_tabs_path_for_test(st: &AppState) -> Option<PathBuf> {
    st.private_side_path()
}

#[cfg(test)]
pub(crate) fn restore_from_saved_file(st: &mut AppState) {
    st.load_tab_restore();
    st.begin_tab_restore(Instant::now());
    st.drain_native_open_jobs();
}

#[cfg(test)]
fn decode(text: &str) -> VecDeque<Entry> {
    decode_with(text, &pictures::Files::new())
}

fn decode_with(text: &str, files: &pictures::Files) -> VecDeque<Entry> {
    let Ok(Value::Array(rows)) = serde_json::from_str(text) else { return VecDeque::new() };
    let mut ids = HashSet::new();
    let mut oc_sessions = HashSet::new();
    let mut out: VecDeque<Entry> = VecDeque::new();
    for row in rows {
        if row["kind"] == "native" {
            if let Some(mut entry) = native_of(&row, files) {
                let key = offer::key(&entry);
                if let Some(kept) = out.iter_mut().find(|row| row.native.is_some() && offer::key(row) == key) {
                    merge_native_work(kept, &mut entry);
                } else {
                    out.push_back(entry);
                }
            }
            continue;
        }
        if row["kind"] == "opencode" && row["mode"] == "chat" {
            let Some(cwd) = row["folder"].as_str().map(PathBuf::from).filter(|p| p.is_absolute()) else {
                continue;
            };
            let Some(active) = row["active"].as_bool() else { continue };
            let oc = read_chat(&row, files);
            let entry = Entry::opencode_chat(cwd, active, oc, offered_of(&row));
            if entry.saved_opencode_id().is_none() || oc_sessions.insert(offer::key(&entry)) {
                out.push_back(entry);
            }
            continue;
        }
        let entry = (|| -> Option<Entry> {
            if row["kind"] == "opencode" {
                let cwd = PathBuf::from(row["folder"].as_str()?);
                let active = row["active"].as_bool()?;
                if !cwd.is_absolute() {
                    return None;
                }
                let opencode_companion = if row["mode"] == "terminal" {
                    row["sessionID"].as_str().filter(|s| crate::opencode_chat_tab::valid_id(s)).map(str::to_owned)
                } else {
                    None
                };
                return Some(Entry {
                    opencode_companion,
                    chat: (row["parkedChat"].is_object() && row["chatPicker"] == true).then_some(true),
                    parked_chat: row["parkedChat"].is_object().then(|| read_chat(&row["parkedChat"], files)),
                    panes: panes_of(&row),
                    offered: offered_of(&row),
                    ..Entry::opencode(cwd, active)
                });
            }
            if row["kind"] == "new" {
                let account = row["account"].as_str().filter(|a| !a.is_empty())?;
                let cwd = PathBuf::from(row["folder"].as_str()?);
                let active = row["active"].as_bool()?;
                // Kept for its draft alone: without one there is nothing to reopen.
                let draft = draft_of(&row)?;
                return cwd.is_absolute().then(|| Entry {
                    account: account.into(),
                    chat: row["chat"].as_bool(),
                    panes: panes_of(&row),
                    draft: Some(draft),
                    opencode: false,
                    offered: offered_of(&row),
                    engine: row.get("engine").and_then(crate::stream_tab::SavedEngine::read),
                    handover_point: row
                        .get("handoverPoint")
                        .and_then(claude_switch_core::compact::HardPoint::from_json),
                    handover_continue_in: row
                        .get("handoverContinueIn")
                        .and_then(claude_switch_core::compact::ContinueIn::from_json),
                    ..Entry::opencode(cwd, active)
                });
            }
            let id = row["id"].as_str()?;
            let account = row["account"].as_str()?;
            let cwd = PathBuf::from(row["folder"].as_str()?);
            let active = row["active"].as_bool()?;
            (valid_id(id) && !account.is_empty() && cwd.is_absolute() && ids.insert(id.to_ascii_lowercase())).then(
                || Entry {
                    id: id.into(),
                    account: account.into(),
                    cwd,
                    active,
                    chat: row["chat"].as_bool(),
                    opencode: false,
                    opencode_chat: None,
                    parked_chat: None,
                    opencode_companion: None,
                    panes: panes_of(&row),
                    draft: draft_of(&row),
                    rename: rename_from(&row),
                    offered: offered_of(&row),
                    unverified: row["unverified"].as_bool() == Some(true),
                    engine: row.get("engine").and_then(crate::stream_tab::SavedEngine::read),
                    expected_owner: row["expectedOwner"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                    approval: SavedApproval::read(
                        &row,
                        id,
                        account,
                        row["expectedOwner"].as_str().filter(|s| !s.is_empty()),
                    ),
                    chosen_folder: row["chosenFolder"].as_bool(),
                    folder_default: folder_default_of(&row),
                    handover_point: row
                        .get("handoverPoint")
                        .and_then(claude_switch_core::compact::HardPoint::from_json),
                    handover_continue_in: row
                        .get("handoverContinueIn")
                        .and_then(claude_switch_core::compact::ContinueIn::from_json),
                    native: None,
                    native_requests: Default::default(),
                    native_has_history: None,
                    native_history_file: None,
                    native_folder_id: None,
                    native_upgraded: false,
                },
            )
        })();
        if let Some(e) = entry {
            out.push_back(e);
        }
    }
    out
}

/// A native tab's row: `{"kind": "native", "folder", "active", "session", "endpoint", "model"}`,
/// or an explicit unresolved recovery row (`"unresolved": true`) whose endpoint/model is not yet
/// known (B3a). It has no `id`, so a Switch from before native tabs skips it and keeps the other rows.
fn native_of(row: &Value, files: &pictures::Files) -> Option<Entry> {
    let cwd = PathBuf::from(row["folder"].as_str()?);
    let active = row["active"].as_bool()?;
    let session = row["session"].as_str().filter(|s| crate::native_chat_tab::valid_native_session_id(s))?;
    let text = |key: &str| row[key].as_str().filter(|s| !s.is_empty() && s.len() <= 256).map(str::to_owned);
    let unresolved = row["unresolved"] == true;
    let saved_mode = row["mode"].as_str();
    let mode = saved_mode.map_or(NativeMode::NEW_TAB, NativeMode::saved);
    let native = if unresolved {
        crate::native_chat_tab::NativeTab {
            scheduled: None,
            session: session.to_owned(),
            endpoint: text("endpoint").unwrap_or_default(),
            model: text("model").unwrap_or_default(),
            mode,
            network: false,
            effort: None,
        }
    } else {
        crate::native_chat_tab::NativeTab {
            scheduled: serde_json::from_value(row["continueAt"].clone()).ok(),
            session: session.to_owned(),
            endpoint: text("endpoint")?,
            model: text("model")?,
            mode,
            network: mode == NativeMode::Sandbox && row["network"] == true,
            effort: row["effort"]
                .as_str()
                .filter(|e| claude_switch_core::config::NATIVE_EFFORTS.contains(e))
                .map(str::to_owned),
        }
    };
    if !cwd.is_absolute() {
        return None;
    }
    let mut entry = Entry::native(cwd, active, native, read_requests(row), offered_of(row));
    entry.native_upgraded = saved_mode.is_none();
    entry.native_has_history = row["hasHistory"].as_bool().or_else(|| unresolved.then_some(true));
    entry.native_history_file = row["historyFile"].as_str().map(PathBuf::from).filter(|p| p.is_absolute());
    entry.native_folder_id = row["folderId"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let chat = read_chat(row, files);
    if chat.draft.is_some() || !chat.unsent.is_empty() {
        entry.opencode_chat = Some(chat);
    }
    if unresolved && entry.opencode_chat.is_none() && entry.native_history_file.is_none() {
        return None;
    }
    Some(entry)
}

/// The saved tabs' text. Storage chooses inline or staged rows after encoding.
fn encode(rows: impl IntoIterator<Item = Entry>) -> String {
    encode_with(rows, &mut pictures::Files::new())
}

fn encode_with(rows: impl IntoIterator<Item = Entry>, files: &mut pictures::Files) -> String {
    Value::Array(
        rows.into_iter()
            .filter_map(|row| {
                let draft = row.draft.as_ref().and_then(bounded).map(|d| draft_json(&d));
                let mut v = if let Some(native) = &row.native {
                    let unresolved = native.endpoint.is_empty() || native.model.is_empty();
                    let mut obj = if unresolved {
                        let mut o = json!({
                            "kind": "native",
                            "unresolved": true,
                            "folder": row.cwd.to_str()?,
                            "active": row.active,
                            "session": native.session,
                        });
                        if !native.endpoint.is_empty() {
                            o["endpoint"] = json!(native.endpoint);
                        }
                        if !native.model.is_empty() {
                            o["model"] = json!(native.model);
                        }
                        o
                    } else {
                        json!({
                            "kind": "native",
                            "folder": row.cwd.to_str()?,
                            "active": row.active,
                            "session": native.session,
                            "endpoint": native.endpoint,
                            "model": native.model,
                        })
                    };
                    // One not opened yet stays as it was, so that what Open changes is still said.
                    if !row.native_upgraded {
                        obj["mode"] = json!(native.mode.name());
                    }
                    if !unresolved {
                        if let Some(s) = &native.scheduled {
                            obj["continueAt"] = json!(s);
                        }
                        // As a Switch from before the modes reads them; it asks in Open.
                        if native.mode == NativeMode::Edits {
                            obj["edits"] = json!(true);
                        }
                        if !cfg!(windows) && native.mode == NativeMode::Sandbox {
                            obj["auto"] = json!(true);
                        }
                        if !cfg!(windows) && native.network {
                            obj["network"] = json!(true);
                        }
                        if let Some(effort) = &native.effort {
                            obj["effort"] = json!(effort);
                        }
                    }
                    if let Some(has_history) = row.native_has_history {
                        obj["hasHistory"] = json!(has_history);
                    }
                    if let Some(file) = row.native_history_file.as_ref().and_then(|p| p.to_str()) {
                        obj["historyFile"] = json!(file);
                    }
                    if let Some(fid) = row.native_folder_id.as_deref() {
                        obj["folderId"] = json!(fid);
                    }
                    if let Some(chat) = &row.opencode_chat {
                        write_chat(&mut obj, chat, files);
                    }
                    write_requests(&mut obj, &row.native_requests);
                    obj
                } else if let Some(oc) = &row.opencode_chat {
                    let mut obj = json!({
                        "kind": "opencode",
                        "mode": "chat",
                        "folder": row.cwd.to_str()?,
                        "active": row.active,
                    });
                    write_chat(&mut obj, oc,files);
                    obj
                } else if row.opencode {
                    if let Some(sid) =
                        row.opencode_companion.as_deref().filter(|s| crate::opencode_chat_tab::valid_id(s))
                    {
                        json!({
                            "kind": "opencode",
                            "mode": "terminal",
                            "sessionID": sid,
                            "folder": row.cwd.to_str()?,
                            "active": row.active,
                        })
                    } else {
                        json!({"kind": "opencode", "folder": row.cwd.to_str()?, "active": row.active})
                    }
                } else if row.id.is_empty() {
                    // A new conversation is saved for its draft.
                    draft.as_ref()?;
                    json!({"kind": "new", "account": row.account, "folder": row.cwd.to_str()?, "active": row.active,
                    "chat": row.chat})
                } else {
                    json!({"id": row.id, "account": row.account, "folder": row.cwd.to_str()?, "active": row.active,
                    "chat":row.chat})
                };
                if let Some(parked) = &row.parked_chat {
                    v["mode"] = json!("terminal");
                    if row.chat == Some(true) {
                        v["chatPicker"] = json!(true);
                    }
                    v["parkedChat"] = json!({});
                    write_chat(&mut v["parkedChat"], parked,files);
                }
                if let Some(panes) = row.panes {
                    v["panes"] = panes;
                }
                if let Some(draft) = draft.filter(|_| !row.opencode) {
                    v["draft"] = draft;
                }
                if let Some((name, after_handover)) = row.rename.filter(|_| !row.opencode) {
                    v["rename"] = json!({"name": name, "afterHandover": after_handover});
                }
                if row.offered > 0 {
                    v["offered"] = json!(row.offered);
                }
                if row.unverified && !row.opencode && !row.id.is_empty() {
                    v["unverified"] = json!(true);
                }
                if let Some(engine) = row.engine.filter(|_| !row.opencode) {
                    v["engine"] = json!(engine.key());
                }
                if let Some(point) = row.handover_point.filter(|_| !row.opencode) {
                    v["handoverPoint"] = point.to_json();
                }
                if let Some(continue_in) = row.handover_continue_in.filter(|_| !row.opencode) {
                    v["handoverContinueIn"] = continue_in.to_json();
                }
                if let Some(owner) = row.expected_owner.filter(|o| !o.is_empty() && !row.opencode && !row.id.is_empty())
                {
                    v["expectedOwner"] = json!(owner);
                }
                if !row.opencode && !row.id.is_empty() {
                    if let Some(approval) = row.approval {
                        v["resumeApproval"] = approval.json();
                    }
                    if let Some(remember) = row.chosen_folder {
                        v["chosenFolder"] = json!(remember);
                    }
                    if let Some((folder, app, by_owner)) = row.folder_default
                        && let Some(folder) = folder.to_str()
                    {
                        v["folderDefault"] = json!({"folder": folder, "app": if app == App::Cli { "cli" } else { "desktop" }, "byOwner": by_owner});
                    }
                }
                Some(v)
            })
            .collect(),
    )
    .to_string()
}

fn path(source: &Source) -> Option<PathBuf> {
    source.window_file().map(|p| p.with_file_name("terminal-tabs.json"))
}

#[cfg(test)]
fn snapshot(tabs: &Tabs) -> Vec<Entry> {
    rows(tabs, false)
}

/// The tabs to save. `launched` (a save while the window runs): a tab whose live record is
/// missing for the moment (the CLI has not written it yet, or is between sessions) keeps the id
/// it was opened with or last verified as (`Tab::session`, never a guess), so the save does not
/// drop the tab. After `/clear` or `/fork` the new session is verified only once its transcript
/// exists; until then the tab keeps the session it last had verified (`Tab::last_verified`), a
/// conversation the user had in that tab, rather than dropping out of the file. A tab whose
/// program has ended stays in such a save as it was while it ran, for as long as it is in the
/// strip: when Windows shuts down it ends the programs first, and a save in the moments before
/// Switch itself is ended must not take those tabs for closed ones.
fn rows(tabs: &Tabs, launched: bool) -> Vec<Entry> {
    // A tab whose program ended stays in a save while the window runs only for [`ENDED_KEPT`]
    // after that (a tab that ended before it was dated, never in this build, stays).
    let kept = |t: &crate::tabs::Tab| {
        !launched
            || t.term.ended.is_none()
            || t.lost.is_some()
            || t.parked_chat.is_some()
            || t.flipping.is_some()
            || t.term.ended_at.is_none_or(|at| at.elapsed() <= ENDED_KEPT)
            || draft_of_tab(t).is_some()
    };
    let entry = |t: &crate::tabs::Tab| {
        let id = saved_id(t, launched)?.clone();
        let account = t.account.clone()?;
        let cwd = t.cwd.clone()?;
        let rename = rename_of(t, &id);
        let approval = SavedApproval::of(t, &id, &account);
        Some(Entry {
            id,
            account,
            cwd,
            active: tabs.active == Some(t.id),
            chat: t.pane.as_ref().map(|p| p.chat.enabled),
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: crate::panes::saved::save(&t.panes),
            draft: draft_of_tab(t),
            rename,
            offered: 0,
            unverified: false,
            engine: crate::stream_tab::SavedEngine::of(t),
            expected_owner: t.expected_owner.clone(),
            approval,
            chosen_folder: t.open_folders.as_ref().map(crate::actions::OpenFolders::remembers_choice),
            folder_default: t.open_folders.as_ref().and_then(|folders| folders.default.clone()),
            handover_point: t.auto.point,
            handover_continue_in: t.auto.continue_in,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        })
    };
    // The exit's save keeps only verified sessions, with one exception: a tab whose session is
    // not verified in it but that holds typed text is saved under the id it was opened with or
    // last verified as, marked `unverified`, so that the text is never lost. Reopening resumes
    // that session with the draft, or, if the session is gone, keeps the draft as a new
    // conversation (`keep_draft`).
    let unverified = |t: &crate::tabs::Tab| {
        if launched || t.opencode.is_some() {
            return None;
        }
        let id = t.session.as_ref().or(t.last_verified.as_ref()).filter(|id| valid_id(id))?.clone();
        let draft = draft_of_tab(t)?;
        let account = t.account.clone()?;
        let approval = SavedApproval::of(t, &id, &account);
        Some(Entry {
            id,
            account,
            chat: t.pane.as_ref().map(|p| p.chat.enabled),
            panes: crate::panes::saved::save(&t.panes),
            draft: Some(draft),
            opencode: false,
            unverified: true,
            engine: crate::stream_tab::SavedEngine::of(t),
            expected_owner: t.expected_owner.clone(),
            approval,
            chosen_folder: t.open_folders.as_ref().map(crate::actions::OpenFolders::remembers_choice),
            folder_default: t.open_folders.as_ref().and_then(|folders| folders.default.clone()),
            handover_point: t.auto.point,
            handover_continue_in: t.auto.continue_in,
            ..Entry::opencode(t.cwd.clone()?, tabs.active == Some(t.id))
        })
    };
    // A new conversation not yet started has no session to resume. It is saved when its message
    // box holds a draft, so neither a crash nor closing Switch loses what was being written.
    // Only a tab that never had a session: one that has (or had) one and is not verified in this
    // save is not a new conversation, and a row without its id would reopen as a different one.
    let fresh = |t: &crate::tabs::Tab| {
        if t.session.is_some() || t.last_verified.is_some() {
            return None;
        }
        let pane = t.pane.as_ref().filter(|_| !t.signing_in)?;
        let draft = draft_of_tab(t)?;
        Some(Entry {
            account: t.account.clone()?,
            chat: Some(pane.chat.enabled),
            panes: crate::panes::saved::save(&t.panes),
            draft: Some(draft),
            opencode: false,
            engine: crate::stream_tab::SavedEngine::of(t),
            handover_point: t.auto.point,
            handover_continue_in: t.auto.continue_in,
            ..Entry::opencode(t.cwd.clone()?, tabs.active == Some(t.id))
        })
    };
    let active = tabs.shown().and_then(entry).map(|t| t.id.to_ascii_lowercase());
    let chat_sessions: HashSet<String> = tabs.list.iter().filter_map(crate::tabs::Tab::opencode_chat_session).collect();
    let mut ids = HashSet::new();
    tabs.list
        .iter()
        .filter(|t| kept(t))
        .filter_map(|t| {
            if matches!(t.opencode_lookup, Some(TerminalLookup::Chat)) && t.pending_opencode.is_none() {
                let work = t.parked_work()?;
                return Some(Entry::opencode_chat(
                    work.0.folder.clone(),
                    tabs.active == Some(t.id),
                    parked_row(work, &t.attention),
                    0,
                ));
            }
            if (t.opencode_lookup.is_some() || t.flipping.is_some())
                && let Some(mut row) = t.pending_terminal_row()
            {
                row.active = tabs.active == Some(t.id);
                return Some(row);
            }
            if let Some(native) = &t.native {
                let folder = t.folder.clone()?;
                let requests = t.attention.request_marks();
                let mut row = Entry::native(folder.clone(), tabs.active == Some(t.id), native.clone(), requests, 0);
                row.native_has_history = Some(t.native_had_history);
                row.native_history_file = t.native_history_file.clone();
                row.native_folder_id =
                    t.native_folder_id.clone().or_else(|| claude_switch_core::config::permission_folder_key(&folder));
                if let Some(pane) = &t.opencode_chat {
                    let unsent = clean_oc_unsent(&pane.attach().unsent);
                    let draft = pane.draft().filter(|draft| !draft.is_empty());
                    if draft.is_some() || !unsent.is_empty() {
                        row.opencode_chat = Some(OpenCodeChatRow {
                            requests: Default::default(),
                            session: None,
                            planned_session: None,
                            project: None,
                            draft,
                            unsent,
                        });
                    }
                }
                return Some(row);
            }
            if t.native_opening.is_some() {
                // Native-opening placeholders are serialized solely by their `NativeOpenJob`
                // (`native_open_job_save_entry`), never as OpenCode chat rows.
                return None;
            }
            if let Some(pane) = &t.opencode_chat
                && t.flipping.is_none()
            {
                let attach = pane.attach();
                let session = attach.session.filter(|s| crate::opencode_chat_tab::valid_id(s));
                let planned_session = if session.is_some() {
                    None
                } else {
                    attach.planned_session.filter(|s| crate::opencode_chat_tab::valid_id(s))
                };
                let project = attach.project.filter(|s| crate::opencode_chat_tab::valid_id(s));
                let draft = pane.draft().filter(|s| !s.is_empty());
                let unsent = clean_oc_unsent(&attach.unsent);
                if let Some(saved) = t.pending_terminal_row()
                    && session.is_none()
                    && draft.is_none()
                    && unsent.is_empty()
                {
                    return Some(Entry { active: tabs.active == Some(t.id), ..saved });
                }
                let chat = OpenCodeChatRow {
                    requests: t.attention.request_marks(),
                    session,
                    planned_session,
                    project,
                    draft,
                    unsent,
                };
                return Some(Entry::opencode_chat(attach.folder, tabs.active == Some(t.id), chat, 0));
            }
            match &t.opencode {
                Some(folder)
                    if launched || t.term.ended.is_none() || t.parked_chat.is_some() || t.flipping.is_some() =>
                {
                    // A companion terminal opened from a chat tab is restored only if its chat
                    // tab is no longer open; keep its exact session id so restore never falls back
                    // to `--continue` or launches without a click.
                    if !t.panes.is_split()
                        && t.parked_chat.is_none()
                        && t.flipping.is_none()
                        && t.opencode_companion.as_deref().is_some_and(|sid| chat_sessions.contains(sid))
                    {
                        return None;
                    }
                    let opencode_companion =
                        t.opencode_companion.clone().filter(|s| crate::opencode_chat_tab::valid_id(s));
                    Some(Entry {
                        opencode_companion,
                        parked_chat: t.parked_work().map(|work| parked_row(work, &t.attention)),
                        panes: crate::panes::saved::save(&t.panes),
                        ..Entry::opencode(folder.clone(), tabs.active == Some(t.id))
                    })
                }
                Some(_) => None,
                None => entry(t).or_else(|| unverified(t)).or_else(|| fresh(t)),
            }
        })
        .filter_map(|mut t| {
            let key = t.id.to_ascii_lowercase();
            if !key.is_empty() && (!(t.active || active.as_ref() != Some(&key)) || !ids.insert(key)) {
                t.draft.as_ref()?;
                t.detach_session();
            }
            Some(t)
        })
        .collect()
}

/// What the tab's message box holds that is the user's. The text an in-place handover has put
/// there to send as the new session's first message is Switch's own, not a draft: a crash then
/// must not reopen a session with it waiting in the box (the handover's file is kept and offered
/// by its own mark).
///
/// A JSON tab's messages the user sent that Claude Code has not taken yet (held while starting,
/// queued behind a turn) are kept too, as drafts waiting apart before the box's own: quitting ends
/// the process with a Stop that cancels them, and its reply is never read (review 2, 2026-12-03).
/// They come back as unsent drafts, never sent by themselves. Not one a turn took, nor Switch's
/// own (`Session::untaken`).
fn draft_of_tab(t: &crate::tabs::Tab) -> Option<Draft> {
    let untaken = t.stream.as_ref().map(|st| st.session.untaken()).unwrap_or_default();
    let mut draft = match t.pane.as_ref()?.chat.draft() {
        Some(draft) => draft,
        None if !untaken.is_empty() => Draft::default(),
        None => return None,
    };
    let waiting = untaken.into_iter().map(|text| Draft { text, ..Draft::default() });
    draft.unsent.splice(0..0, waiting);
    if t.in_place.as_ref().is_some_and(|job| job.is_prompt(&draft.text)) {
        draft.text.clear();
    }
    (!draft.text.is_empty() || !draft.files.is_empty() || draft.shell || !draft.unsent.is_empty()).then_some(draft)
}

/// The id a tab is saved under: its verified id, else in a save while the window runs
/// (`launched`) the id it was opened with or last verified as.
fn saved_id(t: &crate::tabs::Tab, launched: bool) -> Option<&String> {
    let kept = t.session.as_ref().or(t.last_verified.as_ref()).filter(|_| launched);
    // A terminal fork knows its allocated destination before its first PID record.
    let fork = t.resume_approval.as_ref().filter(|a| a.account_copy.is_some() && !t.resume_withdrawn);
    t.resume_id.as_ref().or(kept).or_else(|| fork.map(|a| &a.session)).filter(|id| valid_id(id))
}

/// How long a Claude tab may run without a known session before a line about it is written to
/// `tab-identity.log` (once per tab).
const IDENTITY_LOG_AFTER_MS: i64 = 60_000;

/// What `identify_tabs` compared for a tab it could not identify: the tab's process (its parent
/// and image), account and folder, and each running Claude Code record with its process,
/// account, folder and app. No conversation text.
fn identity_line(
    tab: &crate::tabs::Tab,
    pid: u32,
    running: &[Running],
    processes: Option<&process::Processes>,
) -> String {
    let process = match processes.map(|p| p.describe(pid)) {
        None => "process list not read yet".to_owned(),
        Some(None) => "gone".to_owned(),
        Some(Some((parent, image))) => format!("{image} parent={parent}"),
    };
    let records: Vec<String> = running
        .iter()
        .map(|r| {
            format!("[pid={} account={} cwd={} app={:?} id={}]", r.pid, r.account, r.cwd.display(), r.app, r.session_id)
        })
        .collect();
    format!(
        "tab={} pid={pid} ({process}) running={} account={} cwd={} records={}",
        tab.label,
        tab.term.running(),
        tab.account.as_deref().unwrap_or("-"),
        tab.cwd.as_deref().map_or_else(|| "-".to_owned(), |c| c.display().to_string()),
        records.join(" ")
    )
}

/// One line in `tab-identity.log` beside config.json, started again past 64 KiB.
fn write_identity_log(roots: &claude_switch_core::Roots, line: &str) {
    use std::io::Write;
    let Some(dir) = roots.config_file().parent().map(Path::to_owned) else { return };
    let path = dir.join("tab-identity.log");
    let fresh = std::fs::metadata(&path).is_ok_and(|m| m.len() > 64 * 1024);
    let file = std::fs::OpenOptions::new().create(true).append(!fresh).write(true).truncate(fresh).open(&path);
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut file) = file {
        let _ = writeln!(file, "{secs} {line}");
    }
}

/// Never use the session pane's heuristic guess to restore a transcript.
fn live_id<'a>(
    running: &'a [Running],
    account: &str,
    cwd: &Path,
    matches_pid: impl Fn(u32) -> bool,
) -> Option<&'a str> {
    let cwd = folder_key(cwd);
    let mut matches = running.iter().filter(|r| {
        r.app == App::Cli
            && r.account == account
            && folder_key(&r.cwd) == cwd
            && matches_pid(r.pid)
            && valid_id(&r.session_id)
    });
    let id = &matches.next()?.session_id;
    matches.all(|other| &other.session_id == id).then_some(id)
}

type Started = (io::Result<Option<u64>>, Result<(), Refusal>);

impl AppState {
    pub fn resume_warning(&self, session: &Session, account: &str, app: App) -> Option<(String, String)> {
        let carry = self.source.carry_warning(&self.config, session, account);
        let desktop = app == App::Cli && (session.desktop_account.is_some() || session.desktop_id.is_some());
        let text = crate::actions::open_warning(carry.as_deref(), desktop)?;
        let title = if carry.is_some() {
            format!("Open as {}?", self.account_name(account))
        } else {
            "Open in the CLI?".into()
        };
        Some((title, text))
    }

    pub fn prepare_resume(&mut self, session: &Session, account: &str, app: App) -> Result<Launch, Refusal> {
        self.prepare_resume_for_owner(session, account, app, None)
    }

    pub fn prepare_resume_for_owner(
        &mut self,
        session: &Session,
        account: &str,
        app: App,
        expected_owner: Option<&str>,
    ) -> Result<Launch, Refusal> {
        self.prepare_resume_mode(session, account, app, expected_owner, false)
    }

    pub(crate) fn prepare_resume_mode(
        &mut self,
        session: &Session,
        account: &str,
        app: App,
        expected_owner: Option<&str>,
        moved: bool,
    ) -> Result<Launch, Refusal> {
        // A first look, without waiting: the deciding check is the reservation's, under its lock.
        let (running, at) = timed(|| self.source.running_now(&self.config));
        self.running = running;
        self.note_running_seen(None, at);
        self.index_running();
        self.rebuild_view();
        self.source.resume_checked(&self.config, session, account, app, &self.running, moved, |account| {
            self.check_launch_login(account, expected_owner)
        })
    }

    pub(crate) fn prepare_copy(&self, session: &Session, approval: &ResumeApproval) -> Result<Launch, Refusal> {
        self.check_resume_approval(approval)?;
        self.source.fork_checked(&self.config, session, &approval.account, &approval.session, |account| {
            self.check_launch_login(account, approval.owner.as_deref())
        })
    }

    /// Starts `launch`. Terminal and external launches reserve first, while JSON resumes reserve
    /// in the waiting tab at spawn time. An unreadable running record can settle off-thread.
    pub fn start_launch(
        &mut self,
        launch: &Launch,
        approval: Option<ResumeApproval>,
        account: Option<&str>,
        in_tab: bool,
    ) -> Result<Started, Refusal> {
        let session = approval.as_ref().map(|approved| approved.session.as_str()).filter(|id| !id.is_empty());
        let restoring = self.streams.restoring.is_some();
        if in_tab && let Some(opened) = self.try_open_stream_tab(launch, session, account, approval.as_ref()) {
            return Ok((opened.map(Some), Ok(())));
        }
        let fork = launch.args.iter().any(|arg| arg == "--fork-session");
        let reservation = approval
            .as_ref()
            .map(|approved| {
                self.reserve_resume(
                    &approved.session,
                    &approved.account,
                    approved.owner.as_deref(),
                    Some(approved),
                    !fork && !approved.session.is_empty(),
                )
            })
            .transpose()?
            .flatten();
        let started = if in_tab && !self.source.is_demo() {
            self.open_terminal_tab(launch, session.filter(|_| !fork), account, approval.clone(), restoring).map(Some)
        } else {
            self.source.run(launch).map(|()| None)
        };
        if !in_tab && !self.source.is_demo() && started.is_ok() {
            let request = approval.and_then(|a| a.account_copy);
            self.restore.external_owners.launched(launch, account, request, Instant::now());
        }
        let history = reservation.map(|r| r.finish(started.is_ok())).transpose().map(drop);
        Ok((started, history))
    }

    /// The final gate for a waiting tab in either engine. A trust or version wait never holds this reservation.
    pub(crate) fn reserve_tab_resume(
        &self,
        tab: &crate::tabs::Tab,
        session: &str,
        launch_account: Option<&str>,
        resume: bool,
    ) -> Result<Option<claude_switch_core::launch::Reservation>, Refusal> {
        let Some(account) = launch_account
            .filter(|account| tab.account.as_deref() == Some(*account))
            .filter(|_| tab.session.as_deref() == Some(session) && tab.resume_id.as_deref() == Some(session))
        else {
            return Err(Refusal::Invalid(
                "The waiting tab no longer matches its launch. Open the session again to confirm.".into(),
            ));
        };
        let approval = tab.resume_approval.as_ref().filter(|_| !tab.resume_withdrawn);
        self.reserve_resume(session, account, tab.expected_owner.as_deref(), approval, resume)
    }

    fn reserve_resume(
        &self,
        session: &str,
        account: &str,
        owner: Option<&str>,
        approval: Option<&ResumeApproval>,
        resume: bool,
    ) -> Result<Option<claude_switch_core::launch::Reservation>, Refusal> {
        let changed =
            || Refusal::Invalid("The approved session or account changed. Open the session again to confirm.".into());
        let approved = approval.filter(|a| a.matches(session, account, owner)).ok_or_else(changed)?;
        self.check_resume_approval(approved)?;
        if !resume {
            return Ok(None);
        }
        let reservation = self.source.reserve_now(&self.config, session, account)?;
        if let Err(error) = self.check_resume_approval(approved) {
            if let Some(reservation) = reservation {
                reservation.finish(false)?;
            }
            return Err(error);
        }
        Ok(reservation)
    }

    pub(crate) fn check_resume_approval(&self, approved: &ResumeApproval) -> Result<(), Refusal> {
        if approved.source.as_ref().is_some_and(|source| !self.by_id.contains_key(source)) {
            return Err(Refusal::Invalid("The original session is no longer listed. Open it again to confirm.".into()));
        }
        let owner = self.indexed_owner(approved.transcript());
        if approved.transcript_owner.as_deref() != owner
            || approved.fallback_for.as_deref().is_some_and(|fallback| Some(fallback) != owner)
        {
            return Err(Refusal::Invalid("The session's owner changed. Open the session again to confirm.".into()));
        }
        let live = self.resume_login_uuid(&approved.account)?;
        if live == LiveUuid::Unknown || approved.login == LiveUuid::Unknown {
            return Err(Refusal::Invalid(format!(
                "Could not verify the approved login for {}. Refresh and try again.",
                self.account_name(&approved.account)
            )));
        }
        if live != approved.login
            || approved
                .owner
                .as_ref()
                .is_some_and(|owner| !matches!(&live, LiveUuid::Known(Some(uuid)) if uuid == owner))
        {
            return Err(Refusal::Invalid(format!(
                "{} is no longer signed in with the approved login. Open the session again to confirm.",
                self.account_name(&approved.account)
            )));
        }
        Ok(())
    }

    pub(crate) fn indexed_owner(&self, session: &str) -> Option<&str> {
        self.by_id.get(session).and_then(|&i| self.sessions.get(i)).and_then(|s| s.owner_uuid.as_deref())
    }

    pub(crate) fn follow_started_owners(&mut self) {
        if let Some(approval) = &self.desktop_approval {
            approval.observe_owner(self.indexed_owner(&approval.session));
        }
        for tab in &mut self.tabs.list {
            let running = !tab.waiting_to_resume() && tab.any_running();
            let asleep = tab
                .memory
                .asleep()
                .or_else(|| tab.stream.as_ref()?.waiting.as_ref()?.wake.as_ref())
                .filter(|asleep| asleep.has_started());
            if tab.resume_withdrawn || !(running || asleep.is_some()) {
                continue;
            }
            if let Some(session) = tab.resume_id.as_deref().filter(|id| tab.session.as_deref() == Some(*id))
                && let Some(approval) = tab.resume_approval.as_mut().filter(|a| {
                    tab.account.as_deref() == Some(a.account.as_str())
                        && (running
                            || asleep.is_some_and(|asleep| {
                                asleep.session == session
                                    && asleep.account == a.account
                                    && a.session == session
                                    && a.source.is_none()
                            }))
                })
            {
                let owner = self.by_id.get(session).and_then(|&i| self.sessions[i].owner_uuid.as_deref());
                approval.follow_running_session(session, owner);
            }
        }
    }

    pub(crate) fn resume_approval(&self, session: &str, account: &str, owner: Option<&str>) -> ResumeApproval {
        ResumeApproval {
            session: session.into(),
            source: None,
            account: account.into(),
            owner: owner.map(str::to_owned),
            transcript_owner: self.indexed_owner(session).map(str::to_owned),
            login: self.resume_login_uuid(account).unwrap_or(LiveUuid::Unknown),
            fallback_for: None,
            chosen: false,
            account_copy: None,
        }
    }

    /// As [`Self::resume_approval`], for an account the user picked by name.
    pub(crate) fn chosen_approval(&self, session: &str, account: &str) -> ResumeApproval {
        ResumeApproval { chosen: true, ..self.resume_approval(session, account, None) }
    }

    pub(crate) fn resume_login_uuid(&self, slug: &str) -> Result<claude_switch_core::accounts::LiveUuid, Refusal> {
        let account = claude_switch_core::account(&self.config, slug)?;
        self.profile_login(account).map(|(_, login)| login)
    }

    /// Which session each terminal tab's Claude Code runs, from the running records
    /// (`self.running`) and the last process list the running poll read
    /// (`restore.processes`): this never reads the process list itself, which on a loaded
    /// machine with thousands of processes held the window for seconds. A decision the list it
    /// has cannot support waits for the next one (`wants_processes`), and changes nothing
    /// meanwhile.
    pub fn identify_tabs(&mut self) -> bool {
        let mut changed = self.verify_external_owners();
        let snapshot = self.restore.processes.as_ref();
        let now = Instant::now();
        let mut continued = Vec::new();
        let mut lost = Vec::new();
        let mut unidentified = Vec::new();
        for tab in &mut self.tabs.list {
            let (Some(pty), Some(account), Some(cwd)) = (&tab.term.pty, &tab.account, &tab.cwd) else { continue };
            let own = pty.pid();
            let ended = !tab.term.running();
            // The list this tab may be decided on. An ended tab's must have been read after its
            // terminal ended: one read before lists the process that ran in it then. A running
            // tab's, only for the process the npm shim wraps (Windows), must be recent and
            // younger than the tab.
            let list = if ended {
                snapshot.filter(|s| tab.term.ended_at.is_some_and(|at| s.after(at)))
            } else {
                snapshot.filter(|s| s.fresh(tab.term.started_ms, now))
            }
            .map(|s| &s.processes);
            if ended {
                // A terminal that ended while the Claude Code it started still runs (reported
                // after 0.1.11: a new session's tab never got its id, so it was neither shown in
                // Chat nor saved): identified all the same, at every poll until it is, and kept in
                // the saved tabs once its session is known. Let go when the process is gone.
                if tab.pane.is_some() && list.is_none() {
                    // No process list read since it ended (or it could not be read): nothing is
                    // let go or identified until there is.
                    continue;
                }
                let expected = process::filetime(tab.term.started_ms);
                if tab.pane.is_none() || !list.is_some_and(|p| p.claude_alive(own, expected, |pid| p.started(pid))) {
                    tab.end_checked = true;
                    changed |= tab.lost.take().is_some();
                    continue;
                }
                tab.lost.get_or_insert(own);
            } else if process::WRAPS && list.is_none() {
                // The shim's child cannot be told without a recent list: the tab keeps what it has.
                continue;
            }
            // Unix has no shim: the tab's own process is matched alone, and no list is needed.
            let matches = |pid: u32| pid == own || list.is_some_and(|p| p.wraps(own, pid));
            let found = live_id(&self.running, account, cwd, matches);
            // When this tab's own record was read: a scan of another process does not refresh it.
            let seen = found.and_then(|id| live_seen(&self.running, &self.running_seen, id, matches));
            changed |= apply_live_identity(tab, found, seen);
            let known = saved_id(tab, true).is_some();
            if !known
                && tab.pane.is_some()
                && !tab.identity_logged
                && (ended || claude_switch_core::usage::now_ms() as i64 - tab.term.started_ms > IDENTITY_LOG_AFTER_MS)
            {
                tab.identity_logged = true;
                unidentified.push(identity_line(tab, own, &self.running, snapshot.map(|s| &s.processes)));
            }
            if ended && tab.lost_told.is_none_or(|kept| !kept && known) {
                tab.lost_told = Some(known);
                lost.push((tab.label.clone(), own, known));
            }
            continued.extend(tab.pane.as_mut().and_then(|pane| pane.continued.take()));
            if let Source::Real(roots) = &self.source
                && let Some(id) = found.filter(|id| tab.resume_id.as_deref() == Some(*id))
                && let Some(account) = &tab.account
            {
                let key = (tab.id, id.to_owned());
                if !self.restore.verified_owners.contains(&key)
                    && claude_switch_core::launch::record_verified_owner(roots, id, account).is_ok()
                {
                    self.restore.verified_owners.insert(key);
                    if self.selected.as_deref() == Some(id) {
                        self.last_account = Some((id.to_owned(), account.clone()));
                        changed = true;
                    }
                }
            }
        }
        self.restore.verified_owners.retain(|(id, _)| self.tabs.get(*id).is_some());
        for (label, pid, kept) in lost {
            let text = if kept {
                format!(
                    "\"{label}\": Claude Code (process {pid}) still runs, but its terminal in Switch has ended. Its session is kept in the saved tabs and its conversation shows in Chat; close the tab and reopen the session to type into it again."
                )
            } else {
                format!(
                    "\"{label}\": Claude Code (process {pid}) still runs, but its terminal in Switch has ended, and its session is not known yet: the tab is not in the saved tabs until it is. Switch keeps looking and says so when it finds it; what it compared is in tab-identity.log."
                )
            };
            self.warn("A tab's terminal ended while Claude Code still runs", text);
            changed = true;
        }
        if let Source::Real(roots) = &self.source {
            for line in unidentified {
                write_identity_log(roots, &line);
            }
        }
        // The CLI moved a tab to a new session (`/clear`, compaction): Threads shows it as the
        // continuation, as for a handover.
        if !self.marks_read_only
            && continued.iter().fold(false, |linked, (id, parent)| self.marks.set_parent(id, parent) | linked)
        {
            self.save_marks();
        }
        changed
    }

    pub fn load_tab_restore(&mut self) {
        if self.restore.second_window {
            return;
        }
        if let Some(file) = path(&self.source) {
            // Another program may hold the file for a moment (a scanner, a backup): tried again
            // before it counts as unreadable, and then again while the window runs.
            if let Err(error) = self.restore.load_snapshot_retrying(&file) {
                self.restore.save_failed = true;
                self.autosave.unread = true;
                self.error(UNREAD_TITLE, format!("{error} The saved file was left unchanged."));
            }
        }
        self.offer_loaded();
        if !self.autosave.unread && self.restore.pending.is_empty() {
            self.restore.after_update = false;
            self.restart_restored();
        }
    }

    /// The saved tabs as just read become the ones to reopen, with the tabs of second windows
    /// that ended without closing beside them (`side`).
    ///
    /// Files that windows left are offered whether or not the saved tabs could be read: they are
    /// files of their own. While the saved tabs are unread, only they are offered; the rows of the
    /// saved tabs follow once they can be read (`autosave_reread`), beside the ones taken in
    /// already, each tab once.
    fn offer_loaded(&mut self) {
        if self.restore.second_window {
            return;
        }
        let file = path(&self.source);
        let mut picture_missing = false;
        if self.win_file.restore_tabs == RestoreTabs::Never && !self.restore.after_update {
            // Only failed update-forced reopens are offered for manual recovery in this mode.
            if let Some(text) = self.restore.baseline.as_deref() {
                let retry = self
                    .restore
                    .without_paused(decode_with(text, &self.restore.pictures).into())
                    .into_iter()
                    .filter(|row| row.offered == offer::UPDATE_RETRY)
                    .collect();
                self.restore.deferred = autosave::union(retry, std::mem::take(&mut self.restore.deferred)).into();
            }
            file.iter().flat_map(|file| side::orphans(file)).for_each(|(_, left)| left.remove());
            return;
        }
        if self.source.is_demo() {
            self.restore.pending = crate::demo::scan(&self.config)
                .sessions
                .into_iter()
                .filter(|s| s.desktop_id.is_none())
                .take(3)
                .enumerate()
                .map(|(i, s)| Entry {
                    id: s.id,
                    account: "main".into(),
                    cwd: s.cwd,
                    active: i == 1,
                    chat: None,
                    opencode: false,
                    opencode_chat: None,
                    parked_chat: None,
                    opencode_companion: None,
                    panes: None,
                    draft: None,
                    rename: None,
                    offered: 0,
                    unverified: false,
                    engine: None,
                    expected_owner: None,
                    approval: None,
                    chosen_folder: None,
                    folder_default: None,
                    handover_point: None,
                    handover_continue_in: None,
                    native: None,
                    native_requests: Default::default(),
                    native_has_history: None,
                    native_history_file: None,
                    native_folder_id: None,
                    native_upgraded: false,
                })
                .collect();
        } else if !self.autosave.unread
            && let Some(text) = &self.restore.baseline
        {
            // Without the rows that were offered and ignored often enough, and at most so many.
            let answered = std::mem::take(&mut self.restore.answered_unread);
            picture_missing |= pictures::missing(text, &self.restore.pictures);
            let rows = decode_with(text, &self.restore.pictures)
                .into_iter()
                .filter(|r| !answered.contains(&r.answer_key()))
                .collect();
            self.restore.pending = autosave::union(rows, std::mem::take(&mut self.restore.pending)).into();
        }
        let orphans: Vec<_> = file.iter().flat_map(|file| side::orphans(file)).collect();
        let mut retired = self.restore.baseline.as_deref().map(disk::receipts).unwrap_or_default();
        for ((text, _), _) in &orphans {
            self.autosave.absorbed.extend(disk::receipts(text));
        }
        retired.extend(self.autosave.absorbed.iter().cloned());
        for ((text, pictures), left) in orphans {
            if retired.contains(left.name()) {
                left.remove();
                continue;
            }
            picture_missing |= pictures::missing(&text, &pictures);
            self.restore.pending =
                autosave::union(std::mem::take(&mut self.restore.pending).into(), decode_with(&text, &pictures)).into();
            self.autosave.adopt(left);
        }
        if picture_missing {
            self.warn(
                "A saved picture is missing",
                "Its file is gone or damaged. The tabs and their text are kept; add the picture again before you send."
                    .into(),
            );
        }
        let pending = std::mem::take(&mut self.restore.pending);
        let pending = self.restore.without_paused(pending.into());
        self.restore.pending = offer::partition(pending, &mut self.restore.deferred).into();
    }

    /// Whether the running poll should read the process list for [`Self::identify_tabs`]: a
    /// terminal tab is to be decided on it (an ended one, one still to be identified, one to be
    /// written down in `tab-identity.log`, or on Windows any running one, for the npm shim).
    pub(crate) fn wants_processes(&self) -> bool {
        self.tabs.list.iter().any(|tab| {
            tab.term.pty.is_some()
                && tab.account.is_some()
                && tab.cwd.is_some()
                && (tab.lost_unsettled()
                    || tab.needs_identity()
                    || (tab.pane.is_some() && !tab.identity_logged && saved_id(tab, true).is_none())
                    || (process::WRAPS && tab.term.running()))
        })
    }

    /// The session tab `tab` runs, checked now, before an action that must reach that session and
    /// no other (typing into its terminal, renaming, compacting, handing over). `None` when it
    /// cannot be told.
    ///
    /// It is checked on the window's thread, as the action that follows is: an answer from a
    /// poll can be seconds old, and in that time Claude Code may have gone on in another session
    /// (`/clear`, a compaction). But only the tab's own records are read (`scan_pids_now`: the
    /// file named after its process in each CLI folder, not every account's records), they are
    /// not waited for while being written (a record that cannot be read gives `None`, as an
    /// incomplete scan did), and the process list is not walked (`identify_tabs`).
    pub fn recheck_tab_identity(&mut self, tab: u64) -> Option<String> {
        if let Source::Real(roots) = &self.source
            && let Some(own) = self.tabs.get(tab)?.term.pty.as_ref().map(|pty| pty.pid())
        {
            // Windows' process list is one system call, not a file per process: read now, for
            // the shim's child.
            #[cfg(windows)]
            {
                self.restore.processes = Some(process::Snapshot::now());
            }
            let mut pids = vec![own];
            if process::WRAPS {
                // Without a list read whole the shim's child cannot be told, and the tab's id would
                // stand unchecked (`identify_tabs` leaves such a tab alone): refuse instead.
                let snapshot = self.restore.processes.as_ref().filter(|s| s.processes.read())?;
                pids.extend(snapshot.processes.children(own));
            }
            let ((found, complete), at) =
                timed(|| claude_switch_core::running::scan_pids_now(roots, &self.config, &pids));
            if !complete {
                return None;
            }
            merge_running(&mut self.running, &pids, found);
            self.note_running_seen(Some(&pids), at);
            self.index_running();
        }
        self.tabs.get(tab).filter(|t| self.source.is_demo() || t.term.running())?.resume_id.clone()
    }

    pub fn save_tab_restore(&mut self) -> Result<(), Refusal> {
        self.autosave_drain();
        // Drain any pending OpenCode hub updates so quit snapshots include the latest session ID
        // and settled/unsent outbox before detaching.
        self.drain_opencode_chats(Instant::now());
        let restarting = self.switch_update.restarting;
        // The saved tabs are the first window's: a second one neither restores nor replaces them
        // while the first runs, so they survive whichever window closes first.
        if self.restore.second_window || self.autosave.blocked || self.autosave.unread {
            if restarting {
                return Err(Refusal::Invalid("The saved tabs are unavailable.".into()));
            }
            return Ok(());
        }
        let Some(file) = path(&self.source) else { return Ok(()) };
        if self.win_file.restore_tabs == RestoreTabs::Never && !restarting && !self.restore.after_update {
            return self.commit_tab_rows(&file, self.update_retry_rows());
        }
        if self.tabs.list.iter().any(|tab| tab.cwd.is_some())
            && let Source::Real(roots) = &self.source
        {
            let ((running, complete), at) = timed(|| claude_switch_core::running::scan_checked(roots, &self.config));
            if !complete {
                return Err(Refusal::Invalid("The current terminal sessions could not be verified.".into()));
            }
            self.running = running;
            self.note_running_seen(None, at);
            self.identify_tabs();
        }
        // Beside the open tabs, as in the saves while the window runs: an offer not yet answered
        // (closing with new tabs open does not answer it) and the tabs of a first window that
        // ended without closing. Each stays until it is reopened or dismissed, or was offered and
        // ignored in too many runs (`offer`).
        let mut rows = self.rows_to_save(self.own_tab_rows(false));
        if restarting && self.win_file.restore_tabs == RestoreTabs::Never {
            for row in &mut rows {
                if row.opencode_companion.is_some() {
                    row.offered = offer::UPDATE_RETRY;
                }
            }
        }
        self.commit_tab_rows(&file, rows)
    }

    fn commit_tab_rows(&mut self, file: &Path, rows: Vec<Entry>) -> Result<(), Refusal> {
        self.autosave.retire_own_side();
        let mut pictures = pictures::Files::new();
        let text = self.autosave.stamp(encode_with(rows, &mut pictures), file, self.restore.baseline.as_deref());
        self.restore.write(file, text, pictures)?;
        self.autosave.saved_adopted();
        Ok(())
    }

    /// A second window whose first window has gone (it could claim the handover channel) takes
    /// its place: from here on it saves the tabs, its own and beside them the ones the first
    /// window left. Whether that window closed or ended without closing cannot be told, and the
    /// tabs of one that crashed must not be lost, so they are kept either way, when this window
    /// runs on as much as when it closes a moment later (the exit comes through here too).
    ///
    /// The window holds the channel from the claim on, so it is the first window from here on
    /// even when the saved tabs cannot be read (tried three times): it then does what a first
    /// window does that could not read them at its start. It writes nothing over the file, keeps
    /// its tabs in its own file, and reads the file again at every slow check, taking the first
    /// window's rows in beside its own once it can (`autosave_reread`).
    pub fn inherit_tab_restore(&mut self) {
        self.autosave_drain();
        let Some(file) = path(&self.source) else { return };
        if !self.restore.second_window {
            return;
        }
        let read = self.restore.load_snapshot_retrying(&file);
        self.restore.second_window = false;
        if let Some(path) = self.source.window_file()
            && let Ok(Some(text)) = mdshared_app::settings::read(&path)
        {
            self.win_file.restore_tabs = crate::winfile::parse(&text).restore_tabs;
        }
        if read.is_ok() {
            // Read now, whatever the start made of it.
            self.autosave.unread = false;
            self.restore.save_failed = false;
            if self.restore.restarted {
                // The update restart's own process, which got the channel only after the old one
                // was slow to exit: its rows reopen as after an update, whatever the setting.
                self.restore.after_update = true;
                self.offer_loaded();
                if self.restore.pending.is_empty() {
                    self.restore.after_update = false;
                    self.restart_restored();
                }
            } else {
                self.carry_baseline();
            }
        } else {
            self.autosave.unread = true;
            self.restore.save_failed = true;
            self.autosave.carry_when_read = true;
        }
    }

    /// The saved tabs as just read, which the first window left, are kept beside this window's.
    fn carry_baseline(&mut self) {
        self.offer_loaded();
        self.autosave.carry(std::mem::take(&mut self.restore.pending).into());
    }

    pub fn dismiss_tab_restore(&mut self) {
        self.dismiss_saved_tabs(false);
    }

    /// Changing the reopen setting to Never clears the whole previous offer.
    pub(crate) fn clear_tab_restore(&mut self) {
        self.dismiss_saved_tabs(true);
    }

    fn dismiss_saved_tabs(&mut self, all: bool) {
        self.autosave_drain();
        let reset_all = all || self.restore.pending.is_empty() && self.restore.retry_count() == 0;
        if self.autosave.unread {
            let paused = self.restore.paused_row().map(Entry::answer_key);
            self.restore.answered_unread.extend(self.restore.pending.iter().map(Entry::answer_key).chain(paused));
        }
        if all {
            self.restore.deferred.clear();
        } else if self.restore.pending.is_empty() {
            self.restore.take_retry_rows();
        }
        self.restore.pending.clear();
        self.restore.opencode_choice = None;
        self.restore.automatic = false;
        self.restore.waiting = None;
        self.restore.offered_approval = None;
        self.restore.pause = None;
        self.restore.profile_wait = false;
        self.restore.approved.clear();
        self.restore.settled.clear();
        if reset_all {
            self.restore.kept.clear();
            self.autosave.forget_carried();
        }
        self.restore.started = false;
        if self.restore.second_window {
            return;
        }
        if self.autosave.unread || self.autosave.blocked {
            self.checkpoint_input(Instant::now());
        } else if let Some(file) = path(&self.source) {
            let own = if self.win_file.restore_tabs == RestoreTabs::Never {
                self.update_retry_rows()
            } else {
                self.rows_to_save(self.own_tab_rows(true))
            };
            if let Err(e) = self.commit_tab_rows(&file, own) {
                self.error("Could not clear the saved tabs", e.to_string());
            }
        }
    }

    pub fn restore_tabs_if_always(&mut self, now: Instant) -> bool {
        if self.scanned
            && !self.quit
            && self.nothing_over()
            && !self.picture_overlay()
            && !self.restore.started
            && !self.autosave.unread
            && !self.autosave.blocked
            && !self.restore.pending.is_empty()
            && (self.win_file.restore_tabs == RestoreTabs::Always || self.restore.after_update)
            && !self.updates_hold_start()
        {
            // Companion OpenCode terminals are offered rather than auto-launched at startup so
            // Switch never starts `opencode --session` without a click. Under RestoreTabs::Never
            // after an update restart, keep them as UPDATE_RETRY so autosave preserves the offer.
            let offered =
                if self.win_file.restore_tabs == RestoreTabs::Never { offer::UPDATE_RETRY } else { offer::MANUAL };
            if self.restore.pending.iter().all(|row| row.opencode_companion.is_some())
                && (self.autosave.writing.is_some() || self.autosave.tabs_retry.waiting(now))
            {
                return false;
            }
            let mut auto = VecDeque::new();
            let deferred_before = self.restore.deferred.len();
            while let Some(mut row) = self.restore.pending.pop_front() {
                if row.opencode_companion.is_some() {
                    row.offered = offered;
                    self.restore.deferred.push_back(row);
                } else {
                    auto.push_back(row);
                }
            }
            self.restore.pending = auto;
            if self.restore.pending.is_empty() {
                if self.restore.deferred.len() > deferred_before {
                    // Persist the deferred offer tag before clearing the update-restart marker so
                    // a crash before the next autosave does not drop the UPDATE_RETRY row.
                    if let Some(file) = path(&self.source) {
                        let own = if self.win_file.restore_tabs == RestoreTabs::Never {
                            self.update_retry_rows()
                        } else {
                            self.rows_to_save(self.own_tab_rows(true))
                        };
                        if let Err(e) = self.commit_tab_rows(&file, own) {
                            self.restore.pending.extend(self.restore.deferred.drain(deferred_before..));
                            if self.autosave.tabs_retry.failed(now) {
                                self.error("Could not save the OpenCode reopen offer", e.to_string());
                            }
                            self.autosave_soon(now);
                            return false;
                        }
                        self.autosave.tabs_retry.succeeded();
                    }
                    self.restore.after_update = false;
                    self.restart_restored();
                    self.autosave_soon(now);
                }
                return false;
            }
            // A crash inside a launch must not launch the same batch at every startup.
            // Commit a manual-only copy first; if that fails, leave the offer manual.
            if let Some(file) = path(&self.source) {
                for row in &mut self.restore.pending {
                    row.offered = offered;
                }
                let snapshot = self.rows_to_save(self.own_tab_rows(true));
                if let Err(e) = self.commit_tab_rows(&file, snapshot) {
                    self.restore.deferred.append(&mut self.restore.pending);
                    self.error("Could not prepare automatic reopen", e.to_string());
                    return false;
                }
            }
            self.restore.automatic = true;
            self.begin_tab_restore(now);
            return true;
        }
        false
    }

    pub fn restore_with_opencode(&mut self, now: Instant, chat: bool) {
        if !self.restore.started {
            self.restore.opencode_choice = Some(chat);
            self.begin_tab_restore(now);
        }
    }

    pub fn begin_tab_restore(&mut self, now: Instant) {
        // Claude Code's update at the start comes first; the reopen follows it (`cc_update`).
        if self.cc_update_queue(crate::cc_update::Queued::Restore) {
            return;
        }
        if !self.restore.started && self.scanned && self.restore.pending.is_empty() {
            self.restore.pending = self.restore.take_retry_rows();
        }
        if !self.scanned || self.restore.started || self.restore.pending.is_empty() {
            return;
        }
        self.restore.opencode_batch += 1;
        self.restore.timed_out_programs.clear();
        self.restore.initial = self.tabs.active;
        self.restore.started = true;
        self.next_restore_tab(now);
    }

    fn next_restore_tab(&mut self, now: Instant) {
        while let Some(front) = self.restore.pending.front() {
            if !front.opencode {
                let account = front.account.clone();
                if !self.launch_ready(Some(&account)) {
                    self.restore.profile_wait = true;
                    return;
                }
            }
            let mut entry = self.restore.pending.pop_front().unwrap();
            // The last autosave may predate spawn. Once that exact destination
            // exists, resume it and verify the original instead of forking twice.
            if let Some(SavedApproval::Approved(a)) = &mut entry.approval
                && a.account_copy.is_some()
                && a.source.is_some()
                && self.by_id.contains_key(&entry.id)
            {
                a.copy_started();
            }
            if self.autosave.unread {
                self.restore.answered_unread.insert(entry.answer_key());
            }
            if let Some(native) = entry.native.clone() {
                self.restore_native(entry, native);
                continue;
            }
            if entry.opencode {
                self.restore_opencode(entry);
                continue;
            }
            if entry.fresh() {
                if self.restore_fresh(entry) {
                    return;
                }
                continue;
            }
            match self.check_restore(&entry) {
                Ok(session) => {
                    let previous = self.restore.approved.get(&entry.target());
                    if !previous.is_some_and(|approval| approval.matches(&entry)) {
                        let (approval, changed) = self.restore_binding(&entry);
                        if let Some(mut copy) = crate::actions::AccountCopy::new(&approval, App::Cli, false, None) {
                            if approval.chosen {
                                self.restore.waiting = Some(entry);
                                self.restore.offered_approval = Some(approval);
                                return self.confirm_restore_tab(now, true);
                            }
                            copy.restoring = true;
                            let owner = self.session_owner(&entry.id);
                            let warning = self.resume_warning(&session, &entry.account, App::Cli);
                            self.restore.waiting = Some(entry);
                            self.restore.offered_approval = Some(approval);
                            self.account_copy_card(copy, owner, warning.as_ref().map(|(_, text)| text.as_str()));
                            return;
                        }
                        let warning = self.resume_warning(&session, &entry.account, App::Cli).or_else(|| {
                            (changed || previous.is_some()).then(|| {
                                (
                                    format!("Open as {}?", self.account_name(&entry.account)),
                                    "Confirm the currently signed-in login for this saved session.".into(),
                                )
                            })
                        });
                        if let Some((title, text)) = warning {
                            if let Some(r) =
                                self.source.running_now(&self.config).into_iter().find(|r| r.session_id == entry.id)
                            {
                                self.restore_failed(&entry, &self.already_open_text(&r));
                                continue;
                            }
                            self.restore.waiting = Some(entry);
                            self.restore.offered_approval = Some(approval);
                            self.dialog =
                                Some(Dialog::Confirm { title, text, ok: "Continue".into(), then: Pending::RestoreTab });
                            return;
                        }
                        self.restore.approved.insert(entry.target(), RestoreApproval::for_entry(&entry, approval));
                    }
                    if let Some(pause) = self.try_restore(&entry, &session) {
                        self.pause_restore(entry, pause);
                        return;
                    }
                }
                Err(reason) => self.restore_failed(&entry, &reason),
            }
        }
        let active = self.restore.active.or(self.restore.initial).unwrap_or(SESSIONS);
        self.show_tab(active);
        let failures = std::mem::take(&mut self.restore.failures);
        // Rows kept for their drafts are saved beside the tabs now open.
        self.autosave_soon(now);
        self.restore.after_update = false;
        self.restart_restored();
        self.restore.started = false;
        self.restore.approved.clear();
        self.restore.settled.clear();
        self.restore.active = None;
        self.restore.initial = None;
        self.restore.opencode_choice = None;
        self.restore.automatic = false;
        // All native rows, including any with unsent drafts, now own their ids.
        self.drain_opencode_lookups(now);
        if !failures.is_empty() {
            self.toast(format!("{TOAST_PREFIX}{}", failures.join("; ")), now);
        }
    }

    pub(crate) fn continue_profile_restore(&mut self, now: Instant) -> bool {
        if !self.restore.profile_wait || self.quit || !self.nothing_over() || self.picture_overlay() {
            return false;
        }
        let Some(account) = self.restore.pending.front().map(|row| row.account.clone()) else { return false };
        if !self.profiles_ready(Some(&account)) {
            return false;
        }
        self.restore.profile_wait = false;
        self.next_restore_tab(now);
        true
    }

    fn pause_restore(&mut self, entry: Entry, pause: RestorePause) {
        if matches!(pause, RestorePause::Records(_)) {
            self.restore.pending.push_front(entry);
        }
        self.restore.pause = Some(pause);
    }

    pub(crate) fn continue_paused_restore(&mut self, now: Instant) -> bool {
        if self.quit || !self.nothing_over() || self.picture_overlay() {
            return false;
        }
        if !self.restore.started {
            return self.drain_opencode_lookups(now);
        }
        if !self.restore.pause.as_ref().is_some_and(RestorePause::ready) {
            return false;
        }
        if let Some(RestorePause::Version(entry, probe)) = self.restore.pause.take() {
            if let Some(why) = probe.timeout() {
                if let Some(program) = probe.program() {
                    self.restore.timed_out_programs.insert(program.to_owned());
                }
                self.restore_failed(&entry, why);
            } else {
                self.restore.pending.push_front(*entry);
            }
        }
        self.next_restore_tab(now);
        true
    }

    pub(crate) fn restore_as_owner(&mut self, now: Instant, account: String) {
        let Some(offered) = self.restore.offered_approval.as_ref() else { return };
        let mut approval = offered.clone();
        approval.account.clone_from(&account);
        approval.owner.clone_from(&approval.transcript_owner);
        approval.login = LiveUuid::Known(approval.owner.clone());
        approval.fallback_for = None;
        if let Some(row) = self.restore.waiting.as_mut() {
            row.account = account;
            row.expected_owner.clone_from(&approval.owner);
            row.approval = Some(SavedApproval::Approved(approval.clone()));
            row.folder_default = None;
        }
        self.restore.offered_approval = Some(approval);
        self.confirm_restore_tab(now, true);
    }

    pub fn confirm_restore_tab(&mut self, now: Instant, proceed: bool) {
        if proceed
            && let Some(account) = self.restore.waiting.as_ref().map(|row| row.account.clone())
            && self.defer_for_launch(Some(&account), None, |st, now| st.confirm_restore_tab(now, true))
        {
            return;
        }
        let offered = self.restore.offered_approval.take();
        if let Some(mut entry) = self.restore.waiting.take() {
            if let Some(mut approval) = offered.filter(|_| proceed) {
                match self.check_restore(&entry) {
                    Ok(session) => {
                        if crate::actions::foreign_resume(&approval) {
                            let copy = match crate::compact_open::session_id() {
                                Ok(id) => id,
                                Err(error) => {
                                    self.restore_failed(&entry, &error.to_string());
                                    return self.next_restore_tab(now);
                                }
                            };
                            approval = approval.for_account_copy(&session, &copy);
                            entry.id = copy;
                            entry.expected_owner.clone_from(&approval.owner);
                            entry.approval = Some(SavedApproval::Approved(approval.clone()));
                        }
                        self.restore.approved.insert(entry.target(), RestoreApproval::for_entry(&entry, approval));
                        if let Some(pause) = self.try_restore(&entry, &session) {
                            self.pause_restore(entry, pause);
                            return;
                        }
                    }
                    Err(reason) => self.restore_failed(&entry, &reason),
                }
            } else {
                self.restore_failed(&entry, "cancelled");
            }
        }
        self.next_restore_tab(now);
    }

    pub fn restore_prompt_after_cancelled_quit(&mut self, now: Instant) {
        self.restore.offered_approval = None;
        if let Some(entry) = self.restore.waiting.take() {
            self.restore.pending.push_front(entry);
            self.next_restore_tab(now);
        }
    }

    fn check_restore(&self, entry: &Entry) -> Result<Session, String> {
        let transcript = match &entry.approval {
            Some(SavedApproval::Approved(approval)) => approval.transcript(),
            _ => &entry.id,
        };
        let session = self
            .by_id
            .get(transcript)
            .and_then(|&i| self.sessions.get(i))
            .filter(|s| self.source.is_demo() || s.file.is_file())
            .ok_or(GONE)?;
        if self.tab_of_session(&entry.id).is_some() {
            return Err(ALREADY_OPEN.into());
        }
        Ok(session.clone())
    }

    fn restore_binding(&self, item: &Entry) -> (ResumeApproval, bool) {
        if let Some(SavedApproval::Approved(approval)) = &item.approval
            && approval.matches(&item.id, &item.account, item.expected_owner.as_deref())
        {
            let mut approval = approval.clone();
            // Saved immediately after spawn, before the scan saw the fork's owner.
            if approval.account_copy.is_some() && approval.source.is_none() {
                approval.follow_running_session(&item.id, self.indexed_owner(&item.id));
            }
            if self.check_resume_approval(&approval).is_ok() {
                let foreign = crate::actions::foreign_resume(&approval);
                return (approval, foreign);
            }
        }
        let expected = if item.approval.is_none() { item.expected_owner.as_deref() } else { None };
        let mut approval = match &item.approval {
            Some(SavedApproval::Approved(a)) if a.source.is_some() => {
                self.resume_approval(a.transcript(), &item.account, expected).for_copy(&item.id)
            }
            _ => self.resume_approval(&item.id, &item.account, expected),
        };
        // The picked account still stands for the same login; the session's owner was only not
        // known when the tab opened.
        if let Some(SavedApproval::Approved(a)) = &item.approval {
            approval.chosen = a.chosen
                && a.source.is_none()
                && a.login == approval.login
                && (a.transcript_owner.is_none() || a.transcript_owner == approval.transcript_owner);
        }
        // Older rows lack an approval. A known owner and a different login need an explicit choice.
        let fallback = expected.is_none()
            && approval.transcript_owner.is_some()
            && approval.login != LiveUuid::Known(approval.transcript_owner.clone());
        (approval, item.approval.is_some() || fallback)
    }

    fn try_restore(&mut self, item: &Entry, session: &Session) -> Option<RestorePause> {
        let approval = if let Some(previous) = self.restore.approved.get(&item.target()).filter(|a| a.matches(item)) {
            previous.approval.clone()
        } else {
            let (approval, needs_confirmation) = self.restore_binding(item);
            if needs_confirmation {
                self.restore_failed(item, "The saved session needs account confirmation.");
                return None;
            }
            approval
        };
        if crate::actions::foreign_resume(&approval) {
            let reason = self
                .check_resume_approval(&approval)
                .err()
                .map_or_else(|| "The saved session needs account confirmation.".to_owned(), |e| e.to_string());
            self.restore_failed(item, &reason);
            return None;
        }
        let mut session = session.clone();
        if item.chosen_folder.is_some() {
            if !item.cwd.is_dir() {
                self.restore_failed(item, "The chosen folder is unavailable. Choose a folder before opening again.");
                return None;
            }
            session.cwd.clone_from(&item.cwd);
        } else if !self.source.is_demo() && !session.cwd.is_dir() && item.cwd.is_dir() {
            // An older snapshot could save the pending folder before it had a choice marker.
            session.cwd.clone_from(&item.cwd);
        }
        // A JSON-mode tab follows its saved engine and starts when first shown (`stream_tab`).
        self.streams.restoring = Some(crate::stream_tab::Restoring { chat: item.chat, engine: item.engine });
        let launch = if approval.source.is_some() {
            self.prepare_copy(&session, &approval)
        } else {
            self.check_resume_approval(&approval).and_then(|()| {
                self.prepare_resume_for_owner(&session, &item.account, App::Cli, approval.owner.as_deref())
            })
        };
        let copied = approval.source.clone().filter(|_| approval.chosen);
        let result = launch.and_then(|launch| self.start_launch(&launch, Some(approval), Some(&item.account), true));
        self.streams.restoring = None;
        let id = match result {
            Ok((Ok(id), history)) => {
                if let Err(error) = history {
                    self.error("Could not finish the launch record", error.to_string());
                }
                id.or_else(|| self.source.is_demo().then(|| self.fake_restored_tab(item, &session)))
            }
            Ok((Err(e), _)) => {
                if let Some(probe) = crate::cc_update::own::verification_pending(&e) {
                    return Some(RestorePause::Version(Box::new(item.clone()), probe));
                }
                if let Some(program) = crate::cc_update::own::timed_out_program(&e) {
                    self.restore.timed_out_programs.insert(program.to_owned());
                }
                self.restore_failed(item, &e.to_string());
                None
            }
            Err(e) => {
                if matches!(e, Refusal::Unverified(_))
                    && self.restore.settled.insert(item.target())
                    && let Some(pause) = self.settle_restore_records()
                {
                    return Some(RestorePause::Records(pause));
                }
                self.restore_failed(item, &e.to_string());
                None
            }
        };
        if let (Some(id), Some(chat)) = (id, item.chat)
            && let Some(pane) = self.tabs.get_mut(id).and_then(|tab| tab.pane.as_mut())
        {
            pane.restore_chat_layout(chat);
        }
        if let (Some(id), Some(original)) = (id, copied) {
            self.offer_copy_undo(Instant::now(), id, &original, App::Cli, None);
        }
        if let Some(id) = id {
            if let Some(remember) = item.chosen_folder
                && let Some(tab) = self.tabs.get_mut(id)
            {
                let folders =
                    crate::actions::OpenFolders::restored(&item.id, &item.cwd, remember, item.folder_default.clone());
                if tab.waiting_to_resume() {
                    tab.open_folders = Some(folders);
                } else {
                    self.finish_open_folders(&item.account, folders);
                }
            }
            self.restore_tab_extras(id, item);
        }
        if let (Some(id), Some(panes)) = (id, &item.panes) {
            self.restore_panes(id, panes);
        }
        if item.active && id.is_some() {
            self.restore.active = id;
        }
        None
    }

    pub(crate) fn settle_restore_records(&self) -> Option<Job<()>> {
        let roots = self.source.roots()?.clone();
        let config = self.config.clone();
        Job::start(self.wake_fn(), move |_, _| {
            claude_switch_core::running::settle(&roots, &config);
        })
        .ok()
    }

    /// What a reopened tab gets back beside its session: the draft in Chat's message box (only
    /// put there, never sent; attached files that are gone are left out) and the `/rename` it
    /// was still to send, which waits for an idle prompt as before.
    fn restore_tab_extras(&mut self, id: u64, item: &Entry) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        if let Some(point) = item.handover_point {
            tab.auto.point = Some(point);
        }
        if let Some(continue_in) = item.handover_continue_in {
            tab.auto.continue_in = Some(continue_in);
        }
        if let Some((name, after_handover)) = &item.rename
            && tab.cli_rename.is_none()
        {
            let mut rename = crate::tabs::CliRename::new(item.id.clone(), name.clone());
            rename.after_handover = *after_handover;
            tab.cli_rename = Some(rename);
            tab.cli_rename_status = Some("Waiting for an idle Claude Code prompt.");
        }
        let Some(draft) = &item.draft else { return };
        if let Some(pane) = tab.pane.as_mut() {
            let present = |d: &Draft| Draft {
                files: d.files.iter().filter(|f| f.is_file()).cloned().collect(),
                unsent: Vec::new(),
                ..d.clone()
            };
            let unsent = draft.unsent.iter().map(present).collect();
            if pane.chat.restore_draft(Draft { unsent, ..present(draft) }) {
                return;
            }
        }
        if self.keep_draft(item, NO_PANE) {
            // A tab with no message box (Chat is not there) cannot take the text: it is kept.
            let folder = claude_switch_core::sessions::folder_name(&item.cwd);
            self.restore.failures.push(format!("{folder} (message box unavailable; the draft is kept)"));
        }
    }

    /// A new conversation that had only a draft: a new session starts in its folder as its
    /// account, as from New session, and the draft goes back into its box. Nothing is sent.
    fn restore_fresh(&mut self, mut item: Entry) -> bool {
        let approval =
            item.approval.get_or_insert_with(|| SavedApproval::Approved(self.resume_approval("", &item.account, None)));
        let SavedApproval::Approved(approval) = approval else {
            self.restore_fresh_failed(&item, "the previous approval was withdrawn");
            return false;
        };
        if let Err(error) = self.check_resume_approval(approval) {
            self.restore_fresh_failed(&item, &error.to_string());
            return false;
        }
        let launch = self.source.new_session(&self.config, &item.account, App::Cli, &item.cwd);
        if launch.is_ok() && !self.profiles_ready(Some(&item.account)) {
            self.restore.pending.push_front(item);
            self.restore.profile_wait = true;
            return true;
        }
        self.streams.restoring = Some(crate::stream_tab::Restoring { chat: item.chat, engine: item.engine });
        let started =
            launch.and_then(|launch| self.start_launch(&launch, Some(approval.clone()), Some(&item.account), true));
        self.streams.restoring = None;
        let id = match started {
            Ok((Ok(id), _)) => id,
            Ok((Err(e), _)) => {
                if let Some(probe) = crate::cc_update::own::verification_pending(&e) {
                    self.restore.pause = Some(RestorePause::Version(Box::new(item), probe));
                    return true;
                }
                if let Some(program) = crate::cc_update::own::timed_out_program(&e) {
                    self.restore.timed_out_programs.insert(program.to_owned());
                    self.restore_failed(&item, &e.to_string());
                } else {
                    self.restore_fresh_failed(&item, &e.to_string());
                }
                None
            }
            Err(e) => {
                self.restore_fresh_failed(&item, &e.to_string());
                None
            }
        };
        if let Some(id) = id {
            self.fresh_opened(id, &item);
        }
        false
    }

    /// The new session's tab is open: its draft, layout and panes go back, and it is the active
    /// one when it was.
    fn fresh_opened(&mut self, id: u64, item: &Entry) {
        if let (Some(chat), Some(pane)) = (item.chat, self.tabs.get_mut(id).and_then(|tab| tab.pane.as_mut())) {
            pane.restore_chat_layout(chat);
        }
        self.restore_tab_extras(id, item);
        if let Some(panes) = &item.panes {
            self.restore_panes(id, panes);
        }
        if item.active {
            self.restore.active = Some(id);
        }
    }

    fn restore_fresh_failed(&mut self, item: &Entry, reason: &str) {
        let folder = claude_switch_core::sessions::folder_name(&item.cwd);
        let kept = if self.keep_draft(item, reason) { "; its draft is kept" } else { "" };
        self.restore.failures.push(format!("new session in {folder} with a draft ({reason}{kept})"));
    }

    fn fake_restored_tab(&mut self, item: &Entry, session: &Session) -> u64 {
        let mut term = Term::empty(self.grid);
        term.feed(b"Restored demo session (no program started)\r\n");
        let id = self.tabs.open(
            NewTab {
                label: self.title_of(session).into(),
                color: self.account_color(&item.account),
                session: Some(item.id.clone()),
                account: Some(item.account.clone()),
            },
            term,
        );
        self.tabs.get_mut(id).unwrap().cwd = Some(item.cwd.clone());
        id
    }

    /// Reopens a native tab from its history file, with the endpoint and model it ran on.
    fn restore_native(&mut self, item: Entry, native: crate::native_chat_tab::NativeTab) {
        if let Some(tab) =
            self.tabs.list.iter_mut().find(|tab| tab.native.as_ref().is_some_and(|open| open.session == native.session))
            && let Some(pane) = tab.opencode_chat.as_mut()
        {
            let attach = pane.attach();
            let draft = pane.draft();
            let mut merged = item.clone();
            merged.native_requests = tab.attention.request_marks();
            merged.opencode_chat = Some(OpenCodeChatRow {
                requests: Default::default(),
                session: None,
                planned_session: None,
                project: None,
                draft: draft.clone(),
                unsent: attach.unsent.clone(),
            });
            let mut incoming = item.clone();
            merge_native_work(&mut merged, &mut incoming);
            if let Some(work) = merged.opencode_chat {
                let new = work.unsent.into_iter().filter(|u| !attach.unsent.iter().any(|old| old.id == u.id)).collect();
                pane.adopt_native_work(work.draft.filter(|_| draft.is_none()), new);
            }
            tab.attention.restore_requests(merged.native_requests);
            if item.active {
                self.restore.active = Some(tab.id);
            }
            return;
        }
        let (draft, unsent) =
            item.opencode_chat.as_ref().map(|chat| (chat.draft.clone(), chat.unsent.clone())).unwrap_or_default();
        if let Err(reason) = self.restore_native_via_resolver(item.clone(), native, draft, unsent) {
            self.restore_native_failed(&item, &reason, false);
        }
    }

    fn restore_opencode(&mut self, item: Entry) {
        if !item.reopens_in_chat(self.restore.opencode_choice) {
            let folder = item.cwd.clone();
            let id =
                self.open_started(crate::opencode_tab::label(&folder), self.pal().muted, Term::empty(self.grid), true);
            let tab = self.tabs.get_mut(id).unwrap();
            tab.folder = Some(folder.clone());
            tab.opencode = Some(folder);
            let candidate = item.saved_opencode_id().map(|id| SessionTarget {
                id: id.to_owned(),
                project: item.opencode_chat.as_ref().and_then(|oc| oc.project.clone()),
            });
            tab.opencode_batch = Some(self.restore.opencode_batch);
            if item.active {
                self.restore.active = Some(id);
            }
            tab.reserve_terminal(item, candidate);
            self.start_opencode_lookup(id, self.restore.automatic);
            return;
        }

        match self.reopen_opencode_chat(&item) {
            Ok(id) => {
                if let Some(panes) = &item.panes {
                    self.restore_opencode_shells(panes);
                }
                if item.active {
                    self.restore.active = Some(id);
                }
            }
            Err(e) if item.has_saved_draft() && !item.cwd.is_dir() && !self.source.is_demo() => {
                // Keep the saved text accessible locally even if its folder never returns.
                let id = self.open_started(
                    crate::opencode_tab::label(&item.cwd),
                    self.pal().muted,
                    Term::empty(self.grid),
                    true,
                );
                let tab = self.tabs.get_mut(id).unwrap();
                tab.folder = Some(item.cwd.clone());
                tab.opencode = Some(item.cwd.clone());
                if item.active {
                    self.restore.active = Some(id);
                }
                if let Some(chat) = &item.opencode_chat {
                    tab.attention.restore_requests(chat.requests.clone());
                    tab.parked_chat = item.saved_chat();
                } else {
                    tab.reserve_terminal(item, None);
                }
                self.wait_for_chat(id);
                self.toast(e, Instant::now());
            }
            Err(e) => {
                self.defer_failed_tab(&item);
                let label = crate::opencode_tab::label(&item.cwd);
                self.restore.failures.push(format!("{label} ({e})"));
            }
        }
    }

    /// The reserved terminal has no process yet. Drop its lookup before opening
    /// the picker so a late result cannot start a terminal behind the chat.
    pub(crate) fn pick_instead_of_lookup(&mut self, id: u64) -> Option<String> {
        let tab = self.tabs.get_mut(id)?;
        let saved = &tab.pending_opencode.as_ref()?.row;
        let hint = saved.saved_opencode_id().map(str::to_owned);
        let panes = saved.panes.clone();
        tab.opencode_lookup = None;
        if let Some(panes) = panes {
            let before = self.tabs.active;
            self.restore_opencode_shells(&panes);
            if let Some(active) = before {
                self.show_tab(active);
            }
        }
        hint
    }

    pub(crate) fn resume_from_picker(&mut self, id: u64) {
        self.leave_pending_picker(id);
        self.start_opencode_lookup(id, true);
    }

    // The user is now writing in a separate chat. Keep the old terminal
    // available without starting a lookup or launching anything behind it.
    pub(crate) fn park_lookup_after_picker(&mut self, id: u64) {
        self.leave_pending_picker(id);
        self.wait_for_chat(id);
    }

    fn wait_for_chat(&mut self, id: u64) {
        let tab = self.tabs.get_mut(id).unwrap();
        tab.opencode_lookup = Some(TerminalLookup::Chat);
        tab.term = Term::empty(self.grid);
        tab.term.feed(
            b"Press Enter to retry chat. Use Review unfinished work in the tab menu to read or copy it offline.\r\n",
        );
    }

    fn leave_pending_picker(&mut self, id: u64) {
        let tab = self.tabs.get_mut(id).unwrap();
        let pending = tab.pending_opencode.as_mut().unwrap();
        pending.candidate = pending.row.saved_opencode_id().map(|sid| SessionTarget { id: sid.into(), project: None });
        pending.row.panes = None; // Already reopened as separate shells.
        tab.opencode_chat = None;
        tab.flipping = None;
        tab.opencode_batch = Some(self.restore.opencode_batch);
    }

    pub(crate) fn retry_opencode_lookup(&mut self, id: u64) {
        match self.tabs.get(id).and_then(|t| t.opencode_lookup.as_ref()) {
            Some(TerminalLookup::Chat) => return self.flip_opencode(id),
            Some(TerminalLookup::Confirm) if !self.opencode_terminal_warned => {
                self.warn_opencode_launch(id, crate::dialogs::Pending::ReopenOpencodeTerminal(id));
                return;
            }
            Some(TerminalLookup::Confirm | TerminalLookup::Retry) => {}
            _ => return,
        }
        self.start_opencode_lookup(id, false);
        self.drain_opencode_lookups(Instant::now());
    }

    pub(crate) fn confirm_reopen_opencode_terminal(&mut self, id: u64) {
        if self.tabs.get(id).is_some_and(|t| matches!(t.opencode_lookup, Some(TerminalLookup::Confirm))) {
            self.opencode_terminal_warned = true;
            self.retry_opencode_lookup(id);
        }
    }

    fn start_opencode_lookup(&mut self, id: u64, automatic: bool) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(saved) = &tab.pending_opencode else { return };
        let exact = saved.candidate.clone();
        let folder = saved.row.cwd.clone();
        #[cfg(test)]
        let registration_path = self.restore.test_opencode_registration.clone();
        #[cfg(not(test))]
        let registration_path: Option<PathBuf> = None;
        let budget = std::time::Duration::from_secs(5);
        #[cfg(test)]
        let budget = self.restore.test_opencode_budget.unwrap_or(budget);
        let lookup = if self.source.is_demo() && registration_path.is_none() {
            TerminalLookup::Ready(Ok(VerifiedTerminal { session: exact, expires: Instant::now() + budget, automatic }))
        } else {
            match Job::start(self.wake_fn(), move |_, _| {
                #[cfg(test)]
                if registration_path.is_none() {
                    return Err("no test registration");
                }
                let config = crate::opencode_chat::link::LinkConfig { registration_path, ..Default::default() };
                let session = crate::opencode_chat::link::resolve_terminal(config, folder, exact, budget)?;
                Ok(VerifiedTerminal { session, expires: Instant::now() + budget, automatic })
            }) {
                Ok(job) => TerminalLookup::Running(job),
                Err(_) => TerminalLookup::Ready(Err("could not start the session lookup")),
            }
        };
        let tab = self.tabs.get_mut(id).unwrap();
        if tab.opencode_lookup.is_some() {
            tab.term = Term::empty(self.grid);
        }
        tab.term.feed("Finding the session…\r\n".as_bytes());
        tab.opencode_lookup = Some(lookup);
    }

    /// Jobs belong to their tabs. Closing one drops its result, and neither focus
    /// nor strip order has to be reconstructed when a result arrives.
    fn drain_opencode_lookups(&mut self, now: Instant) -> bool {
        // Tab ids follow saved order even if the user rearranges the strip.
        // Leave later results in their jobs until earlier lookups in that batch finish.
        let mut lookups: Vec<_> = self
            .tabs
            .list
            .iter()
            .filter(|t| t.opencode_lookup.is_some())
            .filter_map(|t| Some((t.id, t.opencode_batch?)))
            .collect();
        lookups.sort_unstable();
        let mut blocked = HashSet::new();
        let mut changed = false;
        for (id, batch) in lookups {
            if blocked.contains(&batch) {
                continue;
            }
            let Some(lookup) = self.tabs.get(id).and_then(|t| t.opencode_lookup.as_ref()) else { continue };
            let result = match lookup {
                TerminalLookup::Running(job) => {
                    // The last wake may arrive before running() turns false.
                    let running = job.running();
                    match job.take() {
                        Some(result) => result,
                        None if running => {
                            blocked.insert(batch);
                            continue;
                        }
                        None => Err("session lookup stopped"),
                    }
                }
                TerminalLookup::Ready(result) => result.clone(),
                TerminalLookup::Confirm | TerminalLookup::Retry | TerminalLookup::Chat => continue,
            };
            changed = true;
            let now = now.max(Instant::now());
            if let Ok(verified) = &result {
                // Recheck the same id and project, or list again for an expired empty result.
                let tab = self.tabs.get_mut(id).unwrap();
                tab.pending_opencode.as_mut().unwrap().candidate = verified.session.clone();
                if now >= verified.expires {
                    blocked.insert(batch);
                    self.start_opencode_lookup(id, verified.automatic);
                    continue;
                }
            }
            if let Err(reason) = result
                .map_err(str::to_owned)
                .and_then(|v| self.start_resolved_terminal(id, v.session.map(|target| target.id), v.automatic, now))
            {
                let tab = self.tabs.get_mut(id).unwrap();
                tab.opencode_lookup = Some(TerminalLookup::Retry);
                tab.term = Term::empty(self.grid);
                tab.term.feed(b"Could not open the session. Press Enter to retry.\r\n");
                if tab.opencode_work().parked {
                    tab.term.feed(b"Use Review unfinished work in the tab menu to read or copy it offline.\r\n");
                }
                let message = format!("{}: {reason}", tab.label);
                self.toast(message, now);
            }
        }
        if changed {
            self.autosave_soon(now);
        }
        changed
    }

    fn start_resolved_terminal(
        &mut self,
        id: u64,
        session: Option<String>,
        automatic: bool,
        now: Instant,
    ) -> Result<(), String> {
        use crate::opencode_tab::Start;
        let tab = self.tabs.get(id).unwrap();
        let item = &tab.pending_opencode.as_ref().unwrap().row;
        if let Some(sid) = &session
            && let Some(other) = self
                .tabs
                .list
                .iter()
                .find(|t| t.id != id && (t.reserves_session(sid, tab) || t.owns_opencode_chat(sid)))
        {
            let other = other.id;
            let panes = item.panes.clone();
            if tab.opencode_work().any() {
                return Err("Session already open. Your unfinished work stays here. Close the other session tab before retrying.".into());
            }
            let message = format!("{} (duplicate session already open)", self.tabs.get(id).unwrap().label);
            if self.tabs.active == Some(id) {
                self.show_tab(other);
            }
            self.close_tab_now(id);
            if let Some(panes) = panes {
                self.restore_opencode_shells(&panes);
            }
            self.toast(message, now);
            return Ok(());
        }
        if session.is_some() && (automatic || !self.opencode_terminal_warned) {
            let tab = self.tabs.get_mut(id).unwrap();
            tab.opencode_lookup = Some(TerminalLookup::Confirm);
            tab.term = Term::empty(self.grid);
            tab.term.feed(b"Press Enter to reopen this session in OpenCode.\r\nThis can replace a running OpenCode server of another version.\r\n");
            return Ok(());
        }
        let start = session.clone().map_or(Start::Fresh, Start::Session);
        let term = self.opencode_term(&item.cwd, &start)?;
        let tab = self.tabs.get_mut(id).unwrap();
        tab.term = term;
        tab.opencode_companion = session;
        tab.opencode_lookup = None;
        let saved = tab.pending_opencode.take().unwrap();
        if let Some(panes) = &saved.row.panes {
            self.restore_panes(id, panes);
        }
        Ok(())
    }

    fn restore_opencode_shells(&mut self, panes: &Value) {
        let Some(saved) = crate::panes::saved::load(panes) else { return };
        for folder in saved.folders {
            match self.shell_term(&folder, self.grid) {
                Ok(term) => {
                    let label = claude_switch_core::launch::shell(&folder).label;
                    let id = self.open_started(label, self.pal().muted, term, false);
                    self.tabs.get_mut(id).unwrap().folder = Some(folder);
                }
                Err(e) => self.restore.failures.push(format!("shell in {} ({e})", folder.display())),
            }
        }
    }

    fn reopen_opencode_chat(&mut self, item: &Entry) -> Result<u64, String> {
        // A terminal launch hint is never the identity of its pending picker.
        if item.opencode_chat.is_some()
            && let Some(sid) = item.saved_opencode_id()
            && let Some(tab) = self.tabs.list.iter().find(|t| t.owns_opencode_chat(sid))
        {
            if item.has_saved_draft() {
                return Err("Session already open. Your saved work is kept separately for retry.".into());
            }
            let label = crate::opencode_tab::label(&item.cwd);
            self.restore.failures.push(format!("{label} (duplicate session already open)"));
            return Ok(tab.id);
        }
        if let Some((attach, draft)) = item.saved_chat() {
            let id = self.open_opencode_chat_tab(attach, draft)?;
            if let Some(chat) = &item.opencode_chat {
                self.tabs.get_mut(id).unwrap().attention.restore_requests(chat.requests.clone());
            }
            return Ok(id);
        }
        let id = self.browse_project_chat(item.cwd.clone(), item.opencode_companion.clone())?;
        if item.parked_chat.is_some() {
            let tab = self.tabs.get_mut(id).unwrap();
            tab.flipping = Some(crate::opencode_chat_tab::Transition::Picking);
            if item.has_saved_draft() {
                self.toast("Session missing? Choose Review unfinished work from the tab menu.".into(), Instant::now());
            }
        }
        self.tabs.get_mut(id).unwrap().reserve_terminal(item.clone(), None);
        Ok(id)
    }

    /// A row that could not be reopened, and what it held typed in its message box, is never
    /// dropped silently. The draft is kept with the row, saved beside the open tabs, so that the
    /// next start offers it again, until it reopens or the offer is dismissed. A session that is
    /// gone is kept as a new conversation in its folder with the draft (nothing is left to
    /// resume), and one that is open in another tab gives the draft to that tab's empty box.
    /// True when the draft was kept or put in a box.
    fn keep_draft(&mut self, item: &Entry, reason: &str) -> bool {
        let Some(draft) = item.draft.clone() else {
            return false;
        };
        if item.opencode {
            return false;
        }
        if reason == ALREADY_OPEN {
            // Into that tab's box, after what is there (a blank line between), when it can take it.
            let tab = self.tab_of_session(&item.id);
            if tab.and_then(|id| self.tabs.get_mut(id)?.pane.as_mut()).is_some_and(|pane| pane.chat.append_draft(draft))
            {
                return true;
            }
        }
        let mut row = item.clone();
        // A later manual restore starts a new attempt. Automatic retries retain their original binding.
        if row.fresh() {
            row.approval = None;
        }
        row.offered = match self.win_file.restore_tabs {
            RestoreTabs::Never => offer::UPDATE_RETRY,
            RestoreTabs::Always => offer::OFFERS_MAX,
            RestoreTabs::Ask => row.offered,
        };
        // No session to resume, or none that this row may take: a new conversation in its folder
        // with the draft, which no open tab can shadow.
        if [GONE, ALREADY_OPEN, NO_PANE].contains(&reason) {
            row.detach_session();
        }
        self.restore.kept.push(row);
        true
    }

    pub(crate) fn restore_native_failed(&mut self, item: &Entry, reason: &str, async_notice: bool) {
        self.restore_failed(item, reason);
        if async_notice {
            let folder = claude_switch_core::sessions::folder_name(&item.cwd);
            let sid = item.native.as_ref().map(|n| n.session.as_str()).unwrap_or(&item.id);
            let draft_note = if item.has_saved_draft() { " Its draft was kept for recovery." } else { "" };
            let picture_note = if item.has_unavailable_picture() {
                " A picture could not be kept and must be pasted again."
            } else {
                ""
            };
            self.warn(
                "Saved native tab was not reopened",
                format!("{folder} · {sid}: {reason}.{draft_note}{picture_note}"),
            );
        }
    }

    fn restore_failed(&mut self, item: &Entry, reason: &str) {
        let reason = if self.keep_draft(item, reason) {
            format!("{reason}; its draft is kept")
        } else {
            if reason != ALREADY_OPEN {
                self.defer_failed_tab(item);
            }
            if item.native.is_some() && item.has_saved_draft() {
                format!("{reason}; its draft is kept")
            } else {
                reason.to_owned()
            }
        };
        let session_id = item.native.as_ref().map(|n| n.session.as_str()).unwrap_or(&item.id);
        let name = self
            .by_id
            .get(session_id)
            .and_then(|&i| self.sessions.get(i))
            .map(|s| self.title_of(s))
            .filter(|name| !name.trim().is_empty());
        let text = name.map_or_else(
            || {
                let folder = claude_switch_core::sessions::folder_name(&item.cwd);
                format!("{folder} · {session_id} ({reason})")
            },
            |name| format!("{name} ({reason})"),
        );
        self.restore.failures.push(text);
    }

    fn defer_failed_tab(&mut self, item: &Entry) {
        let offered =
            if self.win_file.restore_tabs == RestoreTabs::Never { offer::UPDATE_RETRY } else { offer::MANUAL };
        self.restore.kept.push(Entry { offered, ..item.clone() });
    }
}

/// The running records with those of `pids` replaced by `found`, a newer read of theirs, in a
/// full scan's order (account, then process).
fn merge_running(running: &mut Vec<Running>, pids: &[u32], found: Vec<Running>) {
    running.retain(|r| !pids.contains(&r.pid));
    running.extend(found);
    running.sort_by(|a, b| a.account.cmp(&b.account).then(a.pid.cmp(&b.pid)));
}

fn apply_live_identity(tab: &mut crate::tabs::Tab, found: Option<&str>, seen: Option<i64>) -> bool {
    tab.apply_live_identity_seen(found, seen)
}

/// When the newest record naming `id` for a process `matches` takes was read (`running_seen`).
fn live_seen(
    running: &[Running],
    seen: &std::collections::HashMap<u32, i64>,
    id: &str,
    matches: impl Fn(u32) -> bool,
) -> Option<i64> {
    let named = |r: &&Running| r.session_id.eq_ignore_ascii_case(id) && matches(r.pid);
    running.iter().filter(named).filter_map(|r| seen.get(&r.pid)).max().copied()
}

/// A synchronous read of running records, and when it started (Unix ms): what it read is known
/// as of then, not of when it returned.
fn timed<T>(scan: impl FnOnce() -> T) -> (T, i64) {
    let at = claude_switch_core::usage::now_ms() as i64;
    (scan(), at)
}

impl AppState {
    /// When the record of `tab`'s own process (or the child the shim wraps) that names the
    /// session its pane reads was read; `None` without one.
    pub(crate) fn own_record_seen(&self, tab: &crate::tabs::Tab) -> Option<i64> {
        let own = tab.term.pty.as_ref()?.pid();
        let id = tab.pane.as_ref()?.pinned_id()?;
        let list = self
            .restore
            .processes
            .as_ref()
            .filter(|s| s.fresh(tab.term.started_ms, Instant::now()))
            .map(|s| &s.processes);
        live_seen(&self.running, &self.running_seen, id, |pid| pid == own || list.is_some_and(|p| p.wraps(own, pid)))
    }
}

impl Restore {
    /// Saved tabs wait to be reopened.
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Saved tabs are being reopened, or one waits for its question to be answered.
    pub(crate) fn restoring(&self) -> bool {
        self.started || self.waiting.is_some()
    }

    /// [`load_snapshot`](Self::load_snapshot), tried three times with a moment between: another
    /// program may hold the file for a moment (a scanner, a backup).
    fn load_snapshot_retrying(&mut self, file: &Path) -> io::Result<()> {
        let mut read = self.load_snapshot(file);
        for _ in 0..2 {
            if read.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
            read = self.load_snapshot(file);
        }
        read
    }

    fn load_snapshot(&mut self, file: &Path) -> io::Result<()> {
        #[cfg(test)]
        if READ_FAILS.with(|n| n.get().checked_sub(1).inspect(|left| n.set(*left)).is_some()) {
            return Err(io::Error::other("held by another program"));
        }
        (self.baseline, self.pictures) = match disk::load(file) {
            Ok((text, pictures)) => (Some(text), pictures),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, Default::default()),
            Err(error) => return Err(error),
        };
        Ok(())
    }

    #[cfg(test)]
    fn save_snapshot(&mut self, file: &Path, rows: Vec<Entry>) -> Result<(), Refusal> {
        let mut pictures = pictures::Files::new();
        self.write(file, encode_with(rows, &mut pictures), pictures)
    }

    /// Replaces the file only if it still holds what this window last read or wrote (another
    /// window's newer snapshot is refused, not overwritten); the written text is then the
    /// baseline for the next write. The write goes through a temporary file and a rename.
    fn write(&mut self, file: &Path, text: String, pictures: pictures::Files) -> Result<(), Refusal> {
        disk::write(file, &text, Some(self.baseline.as_deref()), &pictures)?;
        self.pictures = pictures;
        self.baseline = Some(text);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrying_a_held_handover_does_not_release_stopped_jobs() {
        use crate::native_chat::{Meter, NativePort};
        use crate::opencode_chat::types::{Command, ModelRef, Port, SendState, Unsent, Update};
        use claude_switch_agent::{
            Config, Format, Secret, Session,
            fake::{self, FakeModel, Tokens},
        };
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        for reopen in [false, true] {
            let dir = crate::testing::Scratch::created("retry-stopped-handover");
            let model =
                FakeModel::start((0..2).map(|_| fake::anthropic_turn(&["Done."], &[], Tokens::default())).collect());
            let open = |name: &str| {
                let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
                config.cwd = dir.to_path_buf();
                config.claude_home = None;
                Session::open_file(name, config, &dir.join(format!("{name}.jsonl")), Arc::new(|| {})).unwrap()
            };
            let wait = |done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !done() {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let old = open("old");
            let finish = old.fake_worker("paused");
            old.stop();
            finish();
            wait(&|| old.shells()[0].ended.is_some());
            let next = open("next");
            old.handover_to(old.version(), &next).unwrap();
            drop(old);
            let meter = Arc::new(Meter::default());
            let port = |s| {
                NativePort::new(
                    s,
                    ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None },
                    None,
                    meter.clone(),
                    Arc::new(|| {}),
                )
            };
            next.fail_history_on(Some("SUMMARY_RETRY"));
            let mut pane = port(next);
            let id = "msg_summary".to_owned();
            assert!(pane.send(Command::Handover { operation: 1, id: id.clone(), text: "SUMMARY_RETRY".into() }));
            wait(&|| !meter.session().unwrap().is_running());
            let held = pane
                .drain()
                .into_iter()
                .find_map(|u| match u {
                    Update::Status(s) => s.outgoing.iter().find(|o| o.state == SendState::Held).cloned(),
                    _ => None,
                })
                .unwrap();
            assert!(model.model_requests().is_empty());
            meter.session().unwrap().fail_history_on(None);
            if reopen {
                let mut row = json!({});
                let mut files = pictures::Files::new();
                write_chat(
                    &mut row,
                    &OpenCodeChatRow {
                        requests: Default::default(),
                        session: None,
                        planned_session: None,
                        project: None,
                        draft: None,
                        unsent: vec![Unsent::new(held.id, held.text)],
                    },
                    &mut files,
                );
                drop(pane);
                pane = port(open("next")).with_unsent(decode_oc_unsent(&row["unsent"], &files));
            }
            assert!(pane.send(Command::SendNow { id }));
            wait(&|| !meter.session().unwrap().is_running());
            let first = model.model_requests()[0].json()["messages"].to_string();
            assert!(first.contains("SUMMARY_RETRY") && !first.contains("REPORT_paused"));
            assert!(pane.send(Command::Send { operation: 2, id: "msg_user".into(), text: "Continue".into() }));
            wait(&|| !meter.session().unwrap().is_running());
            assert_eq!(model.model_requests()[1].json()["messages"].to_string().matches("REPORT_paused").count(), 1);
        }
    }

    /// The checkpoint that lets a handover leave already holds the summary. Switch exits between
    /// that save and the send: reopened, "Send now" must still send a handover, which lifts no Stop.
    #[test]
    fn a_handover_reopened_from_its_checkpoint_still_lifts_no_stop() {
        use crate::native_chat::{Meter, NativePort};
        use crate::opencode_chat::types::{Command, ModelRef, Port};
        use crate::opencode_chat_tab::ChatPane;
        use crate::view::opencode::OpenCodePane;
        use claude_switch_agent::{
            Config, Format, Secret, Session,
            fake::{self, FakeModel, Tokens},
        };
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let dir = crate::testing::Scratch::created("checkpoint-stopped-handover");
        let model =
            FakeModel::start((0..2).map(|_| fake::anthropic_turn(&["Done."], &[], Tokens::default())).collect());
        let open = |name: &str| {
            let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
            config.cwd = dir.to_path_buf();
            config.claude_home = None;
            Session::open_file(name, config, &dir.join(format!("{name}.jsonl")), Arc::new(|| {})).unwrap()
        };
        let wait = |done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let old = open("old");
        let finish = old.fake_worker("paused");
        old.stop();
        finish();
        wait(&|| old.shells()[0].ended.is_some());
        let next = open("next");
        old.handover_to(old.version(), &next).unwrap();
        drop(old);
        let meter = Arc::new(Meter::default());
        let port = |s| {
            NativePort::new(
                s,
                ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None },
                None,
                meter.clone(),
                Arc::new(|| {}),
            )
        };
        // The pane that goes on in `next`, with the summary armed as a handover. It stages the
        // send, and the checkpoint saves it before the send leaves.
        let mut pane = OpenCodePane::new(Box::new(port(next)), dir.to_path_buf(), "SUMMARY_CHECKPOINT".into());
        pane.set_native();
        pane.arm_handover();
        pane.drain();
        assert!(pane.stage_handover(Instant::now()));
        let staged = pane.attach().unsent;
        assert_eq!(staged.len(), 1);
        assert!(model.model_requests().is_empty(), "nothing was sent yet");
        drop(pane);
        let mut row = json!({});
        let mut files = pictures::Files::new();
        write_chat(
            &mut row,
            &OpenCodeChatRow {
                requests: Default::default(),
                session: None,
                planned_session: None,
                project: None,
                draft: None,
                unsent: staged,
            },
            &mut files,
        );
        assert_eq!(row["unsent"][0]["nativeHandover"], json!(true), "{row}");
        // Switch exited between the checkpoint and the send: the tab is reopened from the row.
        let unsent = decode_oc_unsent(&row["unsent"], &files);
        assert_eq!(unsent.len(), 1);
        let id = unsent[0].id.clone();
        let pane = port(open("next")).with_unsent(unsent);
        assert!(pane.send(Command::SendNow { id }));
        wait(&|| !meter.session().unwrap().is_running());
        let first = model.model_requests()[0].json()["messages"].to_string();
        assert!(first.contains("SUMMARY_CHECKPOINT") && !first.contains("REPORT_paused"), "{first}");
        assert!(pane.send(Command::Send { operation: 2, id: "msg_user".into(), text: "Continue".into() }));
        wait(&|| !meter.session().unwrap().is_running());
        assert_eq!(model.model_requests()[1].json()["messages"].to_string().matches("REPORT_paused").count(), 1);
    }

    const A: &str = "11111111-0000-0000-0000-000000000000";
    const B: &str = "22222222-0000-0000-0000-000000000000";

    #[test]
    #[cfg(windows)]
    fn restoring_a_native_tab_requires_fresh_windows_consent() {
        let row = serde_json::json!({
            "folder": r"C:\project", "active": true, "session": A, "endpoint": "test",
            "model": "model", "mode": "sandbox", "auto": true, "network": true
        });
        let tab = native_of(&row, &pictures::Files::new()).unwrap().native.unwrap();
        assert!(tab.mode == NativeMode::Ask && !tab.network);
    }

    /// A row from before the modes opens in Open and stays as it was until then; one with a mode
    /// keeps it, and an older Switch reads what it can of it.
    #[test]
    fn a_saved_native_tab_moves_to_open_once_and_keeps_a_mode_chosen_since() {
        let folder = crate::testing::native("C:/project");
        let row = |extra: Value| {
            let mut row = json!({"kind": "native", "folder": folder, "active": true, "session": A,
                "endpoint": "test", "model": "model"});
            row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            row
        };
        let read = |row: &Value| native_of(row, &pictures::Files::new()).unwrap();
        let written = |entry: Entry| serde_json::from_str::<Vec<Value>>(&encode([entry])).unwrap().remove(0);
        for old in [json!({}), json!({"edits": true}), json!({"auto": true, "network": true})] {
            let entry = read(&row(old));
            assert!(entry.native_upgraded);
            let native = entry.native.clone().unwrap();
            assert!(native.mode == NativeMode::Open && !native.network);
            let again = written(entry);
            assert!(again.get("mode").is_none(), "not opened yet: still to be said, {again}");
            assert!(read(&again).native_upgraded);
        }
        for (mode, legacy) in [(NativeMode::Ask, None), (NativeMode::Edits, Some("edits")), (NativeMode::Open, None)] {
            let entry = read(&row(json!({"mode": mode.name()})));
            assert!(!entry.native_upgraded);
            assert_eq!(entry.native.as_ref().unwrap().mode, mode);
            let again = written(entry);
            assert_eq!(again["mode"], mode.name());
            for key in ["edits", "auto"] {
                assert_eq!(again.get(key).is_some(), legacy == Some(key), "{again}");
            }
        }
        let newer = read(&row(json!({"mode": "reviewed"})));
        assert!(newer.native.unwrap().mode == NativeMode::Ask && !newer.native_upgraded, "a mode unknown here asks");
    }

    #[test]
    fn oversized_saved_tabs_are_not_loaded_or_overwritten() {
        let scratch = crate::testing::Scratch::created("cs-w3-tabs-cap");
        let path = scratch.join("tabs.json");
        let len = claude_switch_core::APP_FILE_LIMIT as u64 + 1;
        std::fs::File::create_new(&path).unwrap().set_len(len).unwrap();
        let mut restore = Restore::default();
        assert_eq!(restore.load_snapshot(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(restore.save_snapshot(&path, vec![]).is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_split_tab_is_saved_with_its_panes_and_reopens_with_them() {
        use crate::panes::saved;
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let tmp = std::env::temp_dir();
        let (left, right) = (tmp.join("pane-a"), tmp.join("pane-b"));
        let layout = json!({
            "tree": {"axis": "right", "ratio": 0.3, "a": 0, "b": {"axis": "down", "ratio": 0.6, "a": 1, "b": 2}},
            "folders": [left.to_str().unwrap(), right.to_str().unwrap()],
            "focus": 2,
        });
        let entry = Entry {
            id: app.sessions[2].id.clone(),
            account: "main".into(),
            cwd: app.sessions[2].cwd.clone(),
            active: true,
            chat: None,
            opencode: false,
            parked_chat: None,
            opencode_companion: None,
            opencode_chat: None,
            panes: Some(layout.clone()),
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        // Through the file and back, as an older build's row without panes too.
        let text = encode([entry.clone()]);
        assert_eq!(decode(&text)[0], entry);
        let mut old = entry.clone();
        old.panes = None;
        assert!(!encode([old.clone()]).contains("panes"));
        app.restore.pending = decode(&text);
        app.begin_tab_restore(Instant::now());
        let tab = app.tabs.list.iter().find(|t| t.resume_id.as_deref() == Some(&entry.id)).unwrap();
        assert_eq!(tab.panes.count(), 3);
        assert_eq!(tab.panes.focus, 2);
        let want = saved::load(&layout).unwrap();
        let rows = snapshot(&app.tabs);
        let again = saved::load(rows[0].panes.as_ref().unwrap()).unwrap();
        assert_eq!(again, want, "saved again as it was read");
        assert_eq!(tab.panes.folders, [(1, left), (2, right)]);
        let text = |t: &crate::term::Term| t.screen.row_text(0);
        assert!(
            text(tab.panes.get(2).unwrap()).contains("pane-b")
                || tab.panes.get(2).unwrap().screen.row_text(1).contains("pane-b")
        );
    }

    /// An update restart reopens the saved tabs once though the setting says Never, and leaves
    /// the setting as it was.
    #[test]
    fn an_update_restart_reopens_the_tabs_once_whatever_the_setting() {
        let prefs = crate::winfile::WindowFile { restore_tabs: RestoreTabs::Never, ..Default::default() };
        let mut app = AppState::new(Source::Demo, None, prefs);
        app.apply_scan(crate::demo::scan(&app.config));
        let entry = Entry {
            id: app.sessions[2].id.clone(),
            account: "main".into(),
            cwd: app.sessions[2].cwd.clone(),
            active: true,
            chat: None,
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        app.restore.pending = [entry.clone()].into();
        assert!(!app.restore_tabs_if_always(Instant::now()), "Never reopens nothing by itself");
        app.restore.after_update = true;
        assert!(app.restore_tabs_if_always(Instant::now()));
        assert!(!app.restore.after_update, "only once");
        assert_eq!(app.win_file.restore_tabs, RestoreTabs::Never);
        assert!(app.tabs.list.iter().any(|t| t.resume_id.as_deref() == Some(&entry.id)));
    }

    #[test]
    fn saved_panes_that_are_not_a_layout_leave_the_tab_unsplit() {
        use crate::panes::saved::load;
        let abs = std::env::temp_dir().join("x");
        let f = abs.to_str().unwrap();
        for bad in [
            json!({"tree": 0, "folders": [], "focus": 0}),
            json!({"tree": {"axis": "right", "ratio": 0.5, "a": 0, "b": 0}, "folders": [f], "focus": 0}),
            json!({"tree": {"axis": "right", "ratio": 0.5, "a": 0, "b": 2}, "folders": [f], "focus": 0}),
            json!({"tree": {"axis": "up", "ratio": 0.5, "a": 0, "b": 1}, "folders": [f], "focus": 0}),
            json!({"tree": {"axis": "right", "ratio": 1.5, "a": 0, "b": 1}, "folders": [f], "focus": 0}),
            json!({"tree": {"axis": "right", "ratio": 0.5, "a": 0, "b": 1}, "folders": ["relative"], "focus": 0}),
            json!({"tree": {"axis": "right", "ratio": 0.5, "a": 0, "b": 1}, "folders": [f], "focus": 7}),
            json!({"tree": {"axis": "right", "ratio": 0.5, "a": 0, "b": 1}, "folders": [f, f, f, f], "focus": 0}),
        ] {
            assert_eq!(load(&bad), None, "{bad}");
        }
        assert!(
            load(&json!({"tree": {"axis": "down", "ratio": 0.5, "a": 1, "b": 0}, "folders": [f], "focus": 1}))
                .is_some()
        );
        assert_eq!(panes_of(&json!({"panes": "x"})), None);
    }

    #[test]
    fn finish_restore_then_save_changed_tabs_from_the_loaded_revision() {
        let scratch = crate::testing::Scratch::new("cs-restore-exit");
        let root = scratch.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root.clone() });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let original = Entry {
            id: app.sessions[2].id.clone(),
            account: "main".into(),
            cwd: app.sessions[2].cwd.clone(),
            active: true,
            chat: None,
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        std::fs::write(&file, encode([original.clone()])).unwrap();
        app.restore.load_snapshot(&file).unwrap();
        app.restore.pending = decode(app.restore.baseline.as_deref().unwrap());
        app.begin_tab_restore(Instant::now());
        assert!(!app.restore.started);
        assert_eq!(snapshot(&app.tabs).len(), 1);
        app.tabs.list.clear();
        app.source = disk;
        app.save_tab_restore().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
        // The write is the new baseline; a snapshot another window wrote since is not replaced.
        assert_eq!(app.restore.baseline.as_deref(), Some("[]"));
        std::fs::write(&file, encode([original.clone()])).unwrap();
        assert!(app.restore.save_snapshot(&file, vec![]).is_err());
        assert_eq!(decode(&std::fs::read_to_string(&file).unwrap()), vec![original]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn records_round_trip_and_untrusted_or_duplicate_rows_are_skipped() {
        let entry = Entry {
            id: A.into(),
            account: "main".into(),
            cwd: std::env::temp_dir().join("folder"),
            active: true,
            chat: Some(true),
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        let invalid = Entry { id: "--bogus".into(), ..entry.clone() };
        let text = encode([entry.clone(), invalid, entry.clone()]);
        assert_eq!(decode(&text), VecDeque::from([entry]));
        assert!(decode("oops").is_empty());
    }

    #[test]
    fn opencode_tabs_are_saved_by_folder_and_reopen_without_a_prompt() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();
        let first = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Prompt("## Goal\nx".into())).unwrap();
        app.open_opencode_tab(&folder, crate::opencode_tab::Start::Fresh).unwrap();
        app.show_tab(first);
        let rows = snapshot(&app.tabs);
        assert_eq!(rows.len(), 2, "two tabs in one folder are both kept");
        assert!(rows.iter().all(|r| r.opencode && r.cwd == folder && r.id.is_empty() && r.account.is_empty()));
        assert!(rows[0].active && !rows[1].active);
        let claude = Entry {
            id: A.into(),
            account: "main".into(),
            cwd: std::env::temp_dir().join("folder"),
            active: false,
            chat: None,
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        let text = encode(rows.iter().cloned().chain([claude.clone()]));
        assert!(!text.contains("--prompt") && !text.contains("Goal"), "the prompt is not saved: {text}");
        let decoded = decode(&text);
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[2], claude);
        assert!(decode(r#"[{"kind":"opencode","folder":"relative","active":true}]"#).is_empty());

        app.tabs.list.clear();
        app.restore.pending = decoded.into_iter().take(1).collect();
        app.begin_tab_restore(Instant::now());
        let tab = app.tabs.shown().expect("reopened and shown");
        assert_eq!(tab.opencode.as_deref(), Some(folder.as_path()));
    }

    #[test]
    fn codex_tabs_are_not_saved_so_they_do_not_reopen_at_startup() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();
        app.open_codex_tab(&folder, None).unwrap();
        app.open_codex_tab(&folder, Some("## Goal\nx")).unwrap();
        assert!(snapshot(&app.tabs).is_empty(), "the exit's save keeps no Codex tab");
        assert!(rows(&app.tabs, true).is_empty(), "nor does a save while the window runs");
    }

    #[test]
    fn empty_folders_start_fresh_without_unresolved_continue() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let a = app.sessions[0].cwd.clone();
        let b = app.sessions.iter().map(|s| s.cwd.clone()).find(|c| folder_key(c) != folder_key(&a)).unwrap();
        app.restore.pending =
            [Entry::opencode(a.clone(), false), Entry::opencode(a.clone(), true), Entry::opencode(b.clone(), false)]
                .into();
        app.begin_tab_restore(Instant::now());
        let starts: Vec<_> = app
            .tabs
            .list
            .iter()
            .map(|t| (t.opencode.clone().unwrap(), t.term.screen.row_text(0).contains("--continue")))
            .collect();
        assert_eq!(starts, [(a.clone(), false), (a, false), (b, false)]);
    }

    #[test]
    fn retrying_an_opencode_tab_starts_fresh_if_the_first_tab_reopened() {
        let dir = crate::testing::Scratch::new("cs-opencode-retry");
        let folder = dir.join("missing");
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.scanned = true;
        app.restore.pending.push_back(Entry::opencode(folder.clone(), false));
        app.begin_tab_restore(Instant::now());
        assert!(app.tabs.list[0].term.screen.row_text(0).contains("new session"));

        // The second attempt fails before spawning because the folder is unavailable.
        app.source = Source::Real(claude_switch_core::Roots { home: dir.to_path_buf(), appdata: dir.to_path_buf() });
        app.restore.pending.push_back(Entry::opencode(folder, true));
        app.begin_tab_restore(Instant::now());
        wait_for_lookups(&mut app);
        let tab = &app.tabs.list[1];
        assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Retry)));
        let id = tab.id;
        app.source = Source::Demo;
        app.retry_opencode_lookup(id);
        assert_eq!(app.tabs.list.len(), 2);
        assert!(app.tabs.list[1].term.screen.row_text(0).contains("new session"));
    }

    #[test]
    fn snapshot_ignores_shells_and_unverified_guesses_and_preserves_order() {
        let mut tabs = Tabs::default();
        let mut open = |label: &str, id: Option<&str>| {
            tabs.open(
                NewTab {
                    label: label.into(),
                    color: [0; 3],
                    session: id.map(str::to_owned),
                    account: Some("main".into()),
                },
                Term::empty((8, 4)),
            )
        };
        let a = open("secret - not stored", Some(A));
        let shell = open("shell", None);
        let b = open("b", Some(B));
        let unknown = open("unknown", None);
        tabs.get_mut(unknown).unwrap().session = Some("33333333-0000-0000-0000-000000000000".into());
        for id in [a, b, unknown] {
            tabs.get_mut(id).unwrap().cwd = Some(crate::testing::native(r"C:\fake").into());
        }
        tabs.list.swap(0, 2);
        tabs.activate(a);
        let rows = snapshot(&tabs);
        assert_eq!(rows.iter().map(|t| (t.id.as_str(), t.active)).collect::<Vec<_>>(), [(B, false), (A, true)]);
        assert!(!encode(rows).contains("secret"));
        tabs.activate(shell);
        assert!(snapshot(&tabs).iter().all(|t| !t.active));
    }

    #[test]
    fn the_active_incarnation_wins_if_the_same_session_has_two_tabs() {
        let mut tabs = Tabs::default();
        for account in ["main", "work"] {
            let tab = tabs.open(
                NewTab { label: "tab".into(), color: [0; 3], session: Some(A.into()), account: Some(account.into()) },
                Term::empty((8, 4)),
            );
            tabs.get_mut(tab).unwrap().cwd = Some(std::env::temp_dir());
        }
        let rows = snapshot(&tabs);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].active);
        assert_eq!(rows[0].account, "work");
    }

    #[test]
    fn always_restores_available_demo_tabs_in_order_and_skips_running_and_missing_sessions() {
        let prefs = crate::winfile::WindowFile { restore_tabs: RestoreTabs::Always, ..Default::default() };
        let mut app = AppState::new(Source::Demo, Some(false), prefs);
        let now = Instant::now();
        app.load_tab_restore();
        assert!(!app.restore_tabs_if_always(now));
        let scan = crate::demo::scan(&app.config);
        let mut missing = app.restore.pending[0].clone();
        missing.id = A.into();
        app.restore.pending.push_back(missing);
        let expected: Vec<_> = app.restore.pending.iter().skip(1).take(2).map(|r| r.id.clone()).collect();
        app.apply_scan(scan);
        assert!(app.restore_tabs_if_always(now));
        assert!(!app.restore_tabs_if_always(now));
        assert!(app.restore.pending.is_empty() && app.dialog.is_none());
        assert_eq!(app.tabs.list.iter().map(|t| t.session.clone().unwrap()).collect::<Vec<_>>(), expected);
        assert_eq!(app.tabs.active, Some(app.tabs.list[0].id));
    }

    #[test]
    fn a_window_that_did_not_claim_the_handover_channel_restores_no_tabs() {
        let prefs = crate::winfile::WindowFile { restore_tabs: RestoreTabs::Always, ..Default::default() };
        let mut app = AppState::new(Source::Demo, Some(false), prefs);
        app.restore.second_window = true;
        app.load_tab_restore();
        assert!(app.restore.pending.is_empty(), "the window holding the channel restores them");
        app.apply_scan(crate::demo::scan(&app.config));
        assert!(!app.restore_tabs_if_always(Instant::now()));
        assert!(app.tabs.list.is_empty());
    }

    #[test]
    fn a_second_window_never_replaces_the_first_windows_saved_tabs_in_any_close_order() {
        let scratch = crate::testing::Scratch::new("cs-restore-second");
        let root = scratch.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root.clone() });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let saved = Entry {
            id: A.into(),
            account: "main".into(),
            cwd: crate::testing::native("C:/a").into(),
            active: true,
            chat: None,
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        std::fs::write(&file, encode([saved.clone()])).unwrap();
        let open = |second: bool| {
            let mut app = AppState::new(Source::Demo, None, Default::default());
            app.restore.second_window = second;
            app.restore.load_snapshot(&file).unwrap();
            app.source = disk.clone();
            app
        };
        // The second window closes first, then again after the first one closed.
        for never in [false, true] {
            let mut second = open(true);
            if never {
                second.win_file.restore_tabs = RestoreTabs::Never;
            }
            second.save_tab_restore().unwrap();
            second.dismiss_tab_restore();
            assert!(second.restore.second_window, "dismissing keeps it a second window");
            second.save_tab_restore().unwrap();
            assert_eq!(decode(&std::fs::read_to_string(&file).unwrap()), vec![saved.clone()]);
        }
        let mut first = open(false);
        let mut second = open(true);
        first.restore.save_snapshot(&file, vec![saved.clone(), Entry { id: B.into(), ..saved.clone() }]).unwrap();
        let written = std::fs::read_to_string(&file).unwrap();
        second.save_tab_restore().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), written, "the first window's close survives");
        first.restore.baseline = Some(written);
        first.save_tab_restore().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_second_window_that_closes_last_saves_its_tabs_beside_the_ones_the_first_window_left() {
        let scratch = crate::testing::Scratch::new("cs-restore-last");
        let root = scratch.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root.clone() });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let first = Entry {
            id: A.into(),
            account: "main".into(),
            cwd: crate::testing::native("C:/a").into(),
            active: true,
            chat: None,
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        };
        std::fs::write(&file, encode([first.clone()])).unwrap();
        let open = |tab: bool| {
            let mut app = AppState::new(Source::Demo, None, Default::default());
            app.restore.second_window = true;
            app.restore.load_snapshot(&file).unwrap();
            app.source = disk.clone();
            if tab {
                let new = NewTab { label: "b".into(), color: [0; 3], session: None, account: Some("main".into()) };
                let id = app.tabs.open(new, Term::empty((8, 4)));
                let tab = app.tabs.get_mut(id).unwrap();
                tab.resume_id = Some(B.into());
                tab.cwd = Some(crate::testing::native("C:/b").into());
                app.tabs.active = Some(id);
            }
            app
        };
        // The first window closed meanwhile and saved other tabs than this window loaded.
        let mut second = open(true);
        let other = Entry { id: "33333333-0000-0000-0000-000000000000".into(), active: false, ..first.clone() };
        let closed = encode([first.clone(), other]);
        std::fs::write(&file, &closed).unwrap();
        second.save_tab_restore().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), closed, "still a second window: nothing written");
        // Closing as the last window (it now holds the channel): its tabs are saved, and beside
        // them the ones the first window left (it may have ended without closing), its own first
        // and the only active one.
        second.inherit_tab_restore();
        second.save_tab_restore().unwrap();
        let saved = decode(&std::fs::read_to_string(&file).unwrap());
        let third = "33333333-0000-0000-0000-000000000000";
        assert_eq!(saved.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [B, A, third]);
        assert_eq!(saved.iter().filter(|e| e.active).map(|e| e.id.as_str()).collect::<Vec<_>>(), [B]);

        // A last window with no tabs of its own leaves the first window's.
        std::fs::write(&file, &closed).unwrap();
        let mut empty = open(false);
        empty.inherit_tab_restore();
        empty.save_tab_restore().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), closed);
        // Unless tabs are never restored: then the snapshot is cleared as for any window.
        empty.win_file.restore_tabs = RestoreTabs::Never;
        empty.save_tab_restore().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ask_waits_for_a_choice_and_warning_cancel_continues_the_batch() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let now = Instant::now();
        app.load_tab_restore();
        app.restore.pending[1].account = "work".into();
        let remaining = app.restore.pending[2].id.clone();
        app.apply_scan(crate::demo::scan(&app.config));
        assert!(!app.restore_tabs_if_always(now));
        assert!(app.tabs.is_empty());
        app.begin_tab_restore(now);
        assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::RestoreTab, .. })));
        assert!(app.tabs.is_empty());
        crate::dialogs::click(&mut app, now, crate::dialogs::CANCEL, 0.0);
        assert_eq!(app.tabs.list.len(), 1);
        assert_eq!(app.tabs.list[0].session.as_deref(), Some(remaining.as_str()));
        app.dismiss_tab_restore();
        app.win_file.restore_tabs = RestoreTabs::Never;
        app.load_tab_restore();
        assert!(app.restore.pending.is_empty());
    }

    #[test]
    fn live_identity_requires_matching_process_folder_and_account_and_rejects_ambiguity() {
        let cwd = PathBuf::from(crate::testing::native(r"C:\test"));
        let running = |id: &str, pid| Running {
            session_id: id.into(),
            pid,
            app: App::Cli,
            account: "main".into(),
            cwd: cwd.clone(),
            version: None,
        };
        let records = [running(A, 10), running(B, 11)];
        assert_eq!(live_id(&records, "main", &cwd, |pid| pid == 10), Some(A));
        assert_eq!(live_id(&records, "elsewhere", &cwd, |_| true), None);
        assert_eq!(live_id(&records, "main", Path::new(&crate::testing::native(r"C:\other")), |_| true), None);
        assert_eq!(live_id(&records, "main", &cwd, |_| true), None);
    }

    #[test]
    fn a_background_fork_of_the_tabs_session_is_not_taken_for_the_tab() {
        // `/fork` (Claude Code 2.1.332) starts a background session in the same folder and account,
        // with its own process and live record (`kind: bg`).
        let cwd = PathBuf::from(crate::testing::native(r"C:\test"));
        let record = |id: &str, pid| Running {
            session_id: id.into(),
            pid,
            app: App::Cli,
            account: "main".into(),
            cwd: cwd.clone(),
            version: None,
        };
        let records = [record(A, 10), record(B, 11)];
        assert_eq!(live_id(&records, "main", &cwd, |pid| pid == 10), Some(A));
    }

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            account: "main".into(),
            cwd: std::env::temp_dir(),
            active: false,
            chat: Some(true),
            opencode: false,
            opencode_chat: None,
            parked_chat: None,
            opencode_companion: None,
            panes: None,
            draft: None,
            rename: None,
            offered: 0,
            unverified: false,
            engine: None,
            expected_owner: None,
            approval: None,
            chosen_folder: None,
            folder_default: None,
            handover_point: None,
            handover_continue_in: None,
            native: None,
            native_requests: Default::default(),
            native_has_history: None,
            native_history_file: None,
            native_folder_id: None,
            native_upgraded: false,
        }
    }

    #[test]
    fn the_engine_a_tab_ran_in_is_saved_and_a_row_without_it_reads_as_none() {
        use crate::stream_tab::SavedEngine;
        let json = Entry { engine: Some(SavedEngine::Json), ..entry(A) };
        let terminal = Entry { engine: Some(SavedEngine::Terminal), ..entry(B) };
        let text = encode([json.clone(), terminal.clone()]);
        assert_eq!(decode(&text), [json, terminal]);
        assert!(!encode([entry(A)]).contains("engine"), "no engine: no key, as older builds wrote");
        assert_eq!(decode(&encode([entry(A)]))[0].engine, None);
    }

    #[test]
    fn a_draft_and_a_pending_rename_round_trip_and_an_older_row_has_neither() {
        let file = std::env::temp_dir().join("attached.txt");
        let mut row = entry(A);
        let waiting = Draft { text: "/model sonnet".into(), ..Default::default() };
        let unsent = vec![waiting, Draft { text: "second".into(), files: vec![file.clone()], ..Default::default() }];
        row.draft = Some(Draft { text: "half a thought".into(), files: vec![file.clone()], shell: true, unsent });
        row.rename = Some(("Build · continued".into(), true));
        let text = encode([row.clone()]);
        assert_eq!(decode(&text)[0], row);
        // Relative attachments and an empty draft are not saved.
        row.draft = Some(Draft { files: vec!["relative.txt".into()], ..Default::default() });
        assert!(!encode([row.clone()]).contains("draft"));
        assert!(!encode([entry(A)]).contains("draft") && !encode([entry(A)]).contains("rename"));
    }

    #[test]
    fn an_uncommitted_large_snapshot_cannot_replace_the_last_good_snapshot() {
        let scratch = crate::testing::Scratch::created("cs-draft-cap");
        let file = scratch.join("terminal-tabs.json");
        let mut restore = Restore::default();
        restore.save_snapshot(&file, vec![entry(A)]).unwrap();
        let draft = Draft { text: "\0".repeat(claude_switch_core::APP_FILE_LIMIT / 6 + 1), ..Default::default() };
        let large = vec![Entry { draft: Some(draft), ..entry(B) }];
        std::fs::write(file.with_extension("json.large-0"), encode(large.clone())).unwrap();
        assert_eq!(decode(&disk::read(&file).unwrap())[0].id, A);
        restore.save_snapshot(&file, large).unwrap();
        std::fs::write(file.with_extension("json.large-1"), "not committed").unwrap();
        assert_eq!(decode(&disk::read(&file).unwrap())[0].id, B);
    }

    #[test]
    fn a_reopened_tab_gets_its_draft_without_missing_files_and_its_pending_rename() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.start_demo_session();
        let tab = app.tabs.active.unwrap();
        let scratch = crate::testing::Scratch::created("cs-draft-files");
        let (here, gone) = (scratch.join("here.txt"), scratch.join("gone.txt"));
        std::fs::write(&here, "x").unwrap();
        let mut row = entry(A);
        row.draft = Some(Draft { text: "not sent".into(), files: vec![here.clone(), gone], ..Default::default() });
        row.rename = Some(("Notes".into(), true));
        app.restore_tab_extras(tab, &row);
        let t = app.tabs.get(tab).unwrap();
        let draft = t.pane.as_ref().unwrap().chat.draft().unwrap();
        assert_eq!((draft.text.as_str(), draft.files), ("not sent", vec![here]));
        let rename = t.cli_rename.as_ref().unwrap();
        assert_eq!((rename.session.as_str(), rename.name.as_str(), rename.after_handover), (A, "Notes", true));
        assert!(!rename.sent);
    }

    /// A JSON tab's messages Claude Code has not taken yet are saved as drafts waiting apart,
    /// before the box's own, so that quitting (whose Stop cancels them) loses none; Switch's own
    /// are not saved, nor one a turn took; the box empty, they are still saved, and they come back
    /// unsent (review 2, 2026-12-03).
    #[test]
    fn a_json_tabs_untaken_messages_are_saved_as_unsent_drafts() {
        use claude_switch_stream::child::Link;
        use claude_switch_stream::wire::Content;
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.start_demo_session();
        let id = app.tabs.active.unwrap();
        let fake = std::sync::Arc::new(claude_switch_stream::fake::Fake::new());
        let link: std::sync::Arc<dyn Link + Sync> = fake;
        let now = std::time::Instant::now();
        let t = app.tabs.get_mut(id).unwrap();
        t.stream = Some(crate::stream_tab::StreamTab::new(link, Some(A.into()), None));
        let session = &mut t.stream.as_mut().unwrap().session;
        session.say("u1".into(), Content::Text("held while starting".into()), now).unwrap();
        session.say_own("g1".into(), Content::Text("a goal's reminder".into()), now).unwrap();
        session.say("u2".into(), Content::Text("second".into()), now).unwrap();
        let untaken = |d: &Draft| d.unsent.iter().map(|u| u.text.clone()).collect::<Vec<_>>();
        let draft = draft_of_tab(t).expect("the box is empty, the messages are kept");
        assert_eq!((draft.text.as_str(), untaken(&draft)), ("", vec!["held while starting".into(), "second".into()]));
        assert!(t.pane.as_mut().unwrap().chat.restore_draft(Draft { text: "typed since".into(), ..Draft::default() }));
        let draft = draft_of_tab(t).unwrap();
        assert_eq!(draft.text, "typed since");
        assert_eq!(untaken(&draft), ["held while starting", "second"]);
        // Back in a tab: the box's text in the box, the messages waiting apart, nothing sent.
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.start_demo_session();
        let next = app.tabs.active.unwrap();
        let row = Entry { draft: Some(draft), ..entry(A) };
        app.restore_tab_extras(next, &row);
        let back = app.tabs.get(next).unwrap().pane.as_ref().unwrap().chat.draft().unwrap();
        assert_eq!(back.text, "typed since");
        assert_eq!(untaken(&back), ["held while starting", "second"]);
        assert_eq!(decode(&encode([row.clone()]))[0], row, "kept in the saved tabs");
    }

    #[test]
    fn restoring_an_owner_selected_tab_refuses_on_login_mismatch_and_loads_older_entries() {
        // 1) Round-trip of `expectedOwner`, omission for explicit tabs, and loading older JSON without it.
        let owned = Entry { expected_owner: Some("u-work".into()), ..entry(A) };
        let explicit = entry(B);
        let text = encode([owned.clone(), explicit.clone()]);
        assert!(text.contains(r#""expectedOwner":"u-work""#));
        assert_eq!(decode(&text), VecDeque::from([owned.clone(), explicit.clone()]));
        let older_json = serde_json::json!([{
            "id": A,
            "account": "work",
            "folder": std::env::temp_dir().to_str().unwrap(),
            "active": true,
            "chat": null
        }])
        .to_string();
        let older = decode(&older_json);
        assert_eq!(older.len(), 1);
        assert_eq!(older[0].expected_owner, None, "older entries load with None");

        // 2) Snapshot persists `Tab::expected_owner` for owner-selected tabs only.
        let mut demo = AppState::new(Source::Demo, Some(false), Default::default());
        demo.apply_scan(crate::demo::scan(&demo.config));
        let t1 = demo.tabs.open(
            NewTab { label: "a".into(), color: [0; 3], session: Some(A.into()), account: Some("work".into()) },
            Term::empty((8, 4)),
        );
        let tab1 = demo.tabs.get_mut(t1).unwrap();
        tab1.cwd = Some(std::env::temp_dir());
        tab1.expected_owner = Some("u-work".into());
        let t2 = demo.tabs.open(
            NewTab { label: "b".into(), color: [0; 3], session: Some(B.into()), account: Some("work".into()) },
            Term::empty((8, 4)),
        );
        demo.tabs.get_mut(t2).unwrap().cwd = Some(std::env::temp_dir());
        let saved = snapshot(&demo.tabs);
        assert_eq!(saved.iter().find(|r| r.id == A).unwrap().expected_owner.as_deref(), Some("u-work"));
        assert_eq!(saved.iter().find(|r| r.id == B).unwrap().expected_owner, None);

        // 3) Restoring an owner-selected tab refuses when `work` is now signed in as a different user.
        let scratch = crate::testing::Scratch::created("restore-owner-mismatch");
        let (mut app, work_json) = crate::testing::owner_session(&scratch, A);
        std::fs::write(&work_json, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
        app.refresh_launch_profiles_for_test();
        let session = app.sessions[app.by_id[A]].clone();

        let mismatch_entry = Entry {
            id: A.into(),
            account: "work".into(),
            cwd: session.cwd.clone(),
            expected_owner: Some("u-work".into()),
            ..entry(A)
        };
        assert!(app.try_restore(&mismatch_entry, &session).is_none());
        assert!(app.tabs.list.is_empty(), "refused restore must not open a tab");
        assert!(
            app.restore.failures.iter().any(|f| f.contains("Work") && f.contains("no longer signed in")),
            "expected owner mismatch refusal, got {:?}",
            app.restore.failures
        );

        // Explicit / older entry (`expected_owner: None`) passes `prepare_resume_for_owner` with None.
        app.prepare_resume_for_owner(&session, "work", App::Cli, older[0].expected_owner.as_deref()).unwrap();
    }

    #[test]
    fn restored_json_tab_checks_its_owner_again_when_first_shown() {
        let scratch = crate::testing::Scratch::created("deferred-restore-owner");
        let (mut app, login) = crate::testing::owner_session(&scratch, A);
        let session = app.sessions[app.by_id[A]].clone();
        app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
        app.config.chat.trust(&session.cwd);
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let saved = Entry {
            account: "work".into(),
            cwd: session.cwd.clone(),
            engine: Some(crate::stream_tab::SavedEngine::Json),
            expected_owner: Some("u-work".into()),
            ..entry(A)
        };
        assert!(app.try_restore(&saved, &session).is_none());
        let id = app.tabs.active.expect("the matching login allows restore");
        assert!(app.tabs.get(id).unwrap().stream.is_some());
        assert!(app.streams.spawned.is_none());

        std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
        assert!(!app.drain_stream_tabs(Instant::now()));
        app.settle_profile_jobs(Instant::now());
        assert!(app.drain_stream_tabs(Instant::now()), "the refusal is drawn on first show");
        assert!(app.streams.spawned.is_none());
        let message = app.info.as_ref().expect("the start was refused").message();
        assert!(message.contains("Work") && message.contains("no longer signed in"), "{message}");

        std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-work"}}"#).unwrap();
        app.refresh_launch_profiles_for_test();
        assert!(app.start_stream_tab(id, Instant::now()), "the tab can start after the owner signs back in");
        assert!(app.streams.spawned.is_some());
    }

    #[test]
    fn per_tab_handover_point_survives_save_and_restore() {
        use claude_switch_core::compact::HardPoint;
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let folder = std::env::temp_dir();
        let tab_a = app.tabs.open(
            NewTab { label: "a".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        app.tabs.get_mut(tab_a).unwrap().cwd = Some(folder.clone());
        app.tabs.get_mut(tab_a).unwrap().auto.set_point(Some(HardPoint::Percent(40)));
        app.tabs
            .get_mut(tab_a)
            .unwrap()
            .auto
            .set_continue_in(Some(claude_switch_core::compact::ContinueIn::SameSession));
        let tab_b = app.tabs.open(
            NewTab { label: "b".into(), color: [0; 3], session: Some(B.into()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        app.tabs.get_mut(tab_b).unwrap().cwd = Some(folder);

        let saved = rows(&app.tabs, true);
        let decoded = decode(&encode(saved));
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].handover_point, Some(HardPoint::Percent(40)));
        assert_eq!(decoded[0].handover_continue_in, Some(claude_switch_core::compact::ContinueIn::SameSession));
        assert_eq!(decoded[1].handover_point, None);
        assert_eq!(decoded[1].handover_continue_in, None);

        // Restoring the decoded entry applies the saved per-tab overrides to the reopened tab.
        let reopened = app.tabs.open(
            NewTab { label: "reopened".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        app.restore_tab_extras(reopened, &decoded[0]);
        assert_eq!(app.tabs.get(reopened).unwrap().auto.point, Some(HardPoint::Percent(40)));
        assert_eq!(
            app.tabs.get(reopened).unwrap().auto.continue_in,
            Some(claude_switch_core::compact::ContinueIn::SameSession)
        );
    }

    #[test]
    fn opencode_chat_rows_round_trip_without_clipping_and_stay_compatible_with_older_switch() {
        use crate::opencode_chat::types::{Attach, Unsent};

        let folder = std::env::temp_dir().join("cs-oc-roundtrip");
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));

        // Save a chat tab with session id, project, draft, and unsent messages (including >1 MiB and >32):
        // Finding 2: saving and decoding must preserve existing oversized rows and text in full.
        let one_mib = 1024 * 1024;
        let mut unsent: Vec<Unsent> = (0..40).map(|i| Unsent::new(format!("msg_{i}"), format!("body {i}"))).collect();
        unsent[0].text = "é".repeat(one_mib / 2 + 100).into();
        let long_unsent_len = unsent[0].text.len();
        let long_draft = "a".repeat(one_mib + 500);
        let long_draft_len = long_draft.len();
        let tab = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: Some("ses_exact_1".into()),
                    planned_session: None,
                    project: Some("proj_1".into()),
                    unsent,
                },
                Some(long_draft.into()),
            )
            .unwrap();
        let saved = snapshot(&app.tabs);
        assert_eq!(saved.len(), 1);
        let oc = saved[0].opencode_chat.as_ref().expect("saved as OpenCode chat");
        assert_eq!(oc.session.as_deref(), Some("ses_exact_1"));
        assert_eq!(oc.project.as_deref(), Some("proj_1"));
        assert_eq!(oc.draft.as_deref().map(str::len), Some(long_draft_len), "draft never clipped on save");
        assert_eq!(oc.unsent.len(), 40, "existing unsent messages past 32 never dropped on save");
        assert_eq!(oc.unsent[0].text.len(), long_unsent_len, "unsent text never clipped on save");

        // Encode alongside a Claude row and a legacy OpenCode row.
        let claude = entry(A);
        let legacy = Entry::opencode(folder.clone(), false);
        let text = encode([claude.clone(), legacy.clone(), saved[0].clone()]);
        let decoded = decode(&text);
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0], claude);
        assert_eq!(decoded[1], legacy, "old row still decodes as legacy terminal OpenCode tab");
        assert_eq!(decoded[2], saved[0], "new row round-trips whole");

        // Simulate an older Switch reading the new JSON (pre-chat decode ignores unknown keys).
        let raw: Vec<Value> = serde_json::from_str(&text).unwrap();
        let older_claude_ids: Vec<String> = raw
            .iter()
            .filter_map(|row| {
                if row["kind"] == "opencode" || row["kind"] == "new" {
                    return None;
                }
                row["id"].as_str().map(str::to_owned)
            })
            .collect();
        let older_opencode_folders: Vec<String> = raw
            .iter()
            .filter_map(|row| (row["kind"] == "opencode").then(|| row["folder"].as_str()).flatten().map(str::to_owned))
            .collect();
        assert_eq!(older_claude_ids, [A], "older Switch keeps its Claude tabs");
        assert_eq!(older_opencode_folders.len(), 2, "older Switch tolerates extra keys on opencode rows");
        let _ = tab;
    }

    #[test]
    fn restoring_opencode_chat_uses_exact_session_even_when_setting_is_off_and_keeps_two_in_one_folder() {
        use crate::opencode_chat::types::{Attach, Unsent};

        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();

        // Two chats in the same folder with distinct (even case-distinct) session ids.
        let first = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: Some("ses_Alpha".into()),
                    planned_session: None,
                    project: Some("proj_A".into()),
                    unsent: vec![Unsent::new("msg_1", "survive restart")],
                },
                Some("draft one".into()),
            )
            .unwrap();
        let _second = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: Some("ses_alpha".into()),
                    planned_session: None,
                    project: None,
                    unsent: vec![],
                },
                None,
            )
            .unwrap();
        app.show_tab(first);

        let text = encode(snapshot(&app.tabs));
        let decoded = decode(&text);
        assert_eq!(decoded.len(), 2, "two chats in one folder stay two");
        assert_ne!(offer::key(&decoded[0]), offer::key(&decoded[1]), "merge keys tell them apart by exact session id");

        // Cross-window union keeps both distinct sessions in one folder and deduplicates an identical one.
        let merged = autosave::union(vec![decoded[0].clone()], [decoded[0].clone(), decoded[1].clone()]);
        assert_eq!(merged.len(), 2);

        // Switch setting OFF, clear tabs, restore: both reopen as chat tabs with exact session ids & unsent!
        app.config.opencode_chat = false;
        app.tabs.list.clear();
        app.restore.pending = decoded;
        app.begin_tab_restore(Instant::now());
        assert_eq!(app.tabs.list.len(), 2);
        assert!(app.tabs.list.iter().all(crate::tabs::Tab::is_opencode_chat));
        let restored_first = &app.tabs.list[0];
        let pane_first = restored_first.opencode_chat.as_ref().unwrap();
        assert_eq!(pane_first.attach().session.as_deref(), Some("ses_Alpha"));
        assert_eq!(pane_first.attach().project.as_deref(), Some("proj_A"));
        assert_eq!(pane_first.attach().unsent, [Unsent::new("msg_1", "survive restart")]);
        assert_eq!(pane_first.draft().as_deref(), Some("draft one"));
        assert_eq!(app.tabs.list[1].opencode_chat.as_ref().unwrap().attach().session.as_deref(), Some("ses_alpha"));
        assert_eq!(app.tabs.active, Some(restored_first.id));
    }

    #[test]
    fn companion_terminal_restores_only_if_its_chat_tab_is_not_open() {
        use crate::opencode_chat::types::Attach;

        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();

        let chat = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: Some("ses_comp".into()),
                    planned_session: None,
                    project: None,
                    unsent: vec![],
                },
                None,
            )
            .unwrap();
        // Open companion terminal tab beside the chat, plus an independent OpenCode terminal tab.
        app.opencode_terminal_warned = true;
        app.ask_open_opencode_terminal(chat);
        let independent = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Fresh).unwrap();
        assert_eq!(app.tabs.list.len(), 3);

        // While the chat tab exists: snapshot saves the chat tab and the independent terminal, NOT the companion.
        let with_chat = snapshot(&app.tabs);
        assert_eq!(with_chat.len(), 2);
        assert_eq!(with_chat.iter().filter(|r| r.opencode_chat.is_some()).count(), 1);
        assert_eq!(with_chat.iter().filter(|r| r.opencode && r.opencode_chat.is_none()).count(), 1);

        // Once the chat tab closes: snapshot saves the companion terminal too (now 2 legacy OpenCode rows).
        app.close_tab_now(chat);
        let without_chat = snapshot(&app.tabs);
        assert_eq!(without_chat.len(), 2);
        assert!(without_chat.iter().all(|r| r.opencode && r.opencode_chat.is_none()));
        let _ = independent;
    }

    #[test]
    fn review_restart_restores_request_acknowledgement() {
        use crate::opencode_chat::types::{Ask, AskKey, Attach, PermissionAsk, Status};
        let mut status = Status::default();
        status.asks.push(Ask::Permission(PermissionAsk {
            key: AskKey { session: "ses_child".into(), id: "per_one".into(), revision: 1 },
            subagent: None,
            action: "read".into(),
            resources: vec![],
            save: vec![],
            message: None,
            native_scope: None,
            for_session: false,
            covers: Default::default(),
            incomplete: false,
        }));
        for (seen, reconnecting) in [(true, false), (true, true), (false, false)] {
            let mut app = AppState::new(Source::Demo, None, Default::default());
            app.apply_scan(crate::demo::scan(&app.config));
            let id = app
                .open_opencode_chat_tab(
                    Attach {
                        folder: app.sessions[0].cwd.clone(),
                        session: Some("ses_root".into()),
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            let tab = app.tabs.get_mut(id).unwrap();
            assert!(tab.attention.observe_chat(&status, false));
            if reconnecting {
                assert!(
                    !tab.attention.observe_chat(&Status { session_sync_pending: true, ..Default::default() }, true)
                );
                assert!(!tab.attention.marked);
            } else if seen {
                assert!(!tab.attention.observe_chat(&status, true));
            }
            if reconnecting {
                let folder = app.sessions[0].cwd.clone();
                app.confirm_open_opencode_terminal(id, "ses_root".into(), folder, true);
                let parked = decode(&encode(snapshot(&app.tabs))).pop_front().unwrap();
                assert_eq!(parked.parked_chat.unwrap().requests.values().copied().collect::<Vec<_>>(), vec![true]);
                app.flip_opencode(id);
                app.apply_opencode_actions(
                    id,
                    Instant::now(),
                    vec![crate::opencode_chat_tab::HostAction::OpenSession(Some(SessionTarget {
                        id: "ses_root".into(),
                        project: None,
                    }))],
                );
            }
            let saved = encode(snapshot(&app.tabs));
            drop(app);
            let mut fresh = AppState::new(Source::Demo, None, Default::default());
            let row = decode(&saved).pop_front().unwrap();
            if seen {
                let mut terminal = AppState::new(Source::Demo, None, Default::default());
                terminal.restore.opencode_choice = Some(false);
                terminal.restore_opencode(row.clone());
                let t = terminal.tabs.list.last().unwrap();
                assert_eq!(t.attention.request_marks(), row.opencode_chat.as_ref().unwrap().requests);
                assert_eq!(t.parked_work().unwrap().0.session.as_deref(), Some("ses_root"));
            }
            let id = fresh.reopen_opencode_chat(&row).unwrap();
            let tab = fresh.tabs.get_mut(id).unwrap();
            // The root sync can complete before the confirmed child's list.
            assert!(!tab.attention.observe_chat(&Status::default(), false));
            assert!(!tab.attention.marked);
            assert!(!tab.attention.observe_chat(&status, false), "old request toasted again");
            let running =
                Status { turn_number: 1, run: crate::opencode_chat::types::RunState::Running, ..status.clone() };
            assert!(!tab.attention.observe_chat(&running, false));
            assert_eq!(tab.attention.marked, !seen);
            assert!(!tab.attention.observe_chat(&status, true));
            assert!(!tab.attention.marked);
        }
    }

    #[test]
    fn duplicate_chat_work_stays_separate_through_decode_union_and_restore() {
        use crate::opencode_chat::types::{Attach, Unsent};

        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();

        // 1. Keep each draft with its own unsent list.
        let raw = json!([
            {
                "kind": "opencode",
                "mode": "chat",
                "folder": folder.to_string_lossy(),
                "active": true,
                "sessionID": "ses_dup",
                "draft": "first draft",
                "unsent": [{"id": "m1", "text": "unsent one"}]
            },
            {
                "kind": "opencode",
                "mode": "chat",
                "folder": folder.to_string_lossy(),
                "active": false,
                "sessionID": "ses_dup",
                "projectID": "proj_dup",
                "draft": "second draft",
                "unsent": [{"id": "m1", "text": "unsent one"}, {"id": "m2", "text": "unsent two"}]
            }
        ])
        .to_string();
        let decoded = decode(&raw);
        assert_eq!(decoded.len(), 2);
        let first = decoded[0].opencode_chat.as_ref().unwrap();
        assert_eq!(first.draft.as_deref(), Some("first draft"));
        assert_eq!(first.unsent, [Unsent::new("m1", "unsent one")]);
        let second = decoded[1].opencode_chat.as_ref().unwrap();
        assert_eq!(second.project.as_deref(), Some("proj_dup"));
        assert_eq!(second.draft.as_deref(), Some("second draft"));
        assert_eq!(second.unsent, [Unsent::new("m1", "unsent one"), Unsent::new("m2", "unsent two")]);

        // 2. Autosave may discard only identical copies of work.
        let kept = Entry::opencode_chat(
            folder.clone(),
            true,
            OpenCodeChatRow {
                requests: Default::default(),
                session: Some("ses_u".into()),
                planned_session: None,
                project: None,
                draft: Some("open draft".into()),
                unsent: vec![Unsent::new("u1", "first unsent")],
            },
            0,
        );
        let extra = Entry::opencode_chat(
            folder.clone(),
            false,
            OpenCodeChatRow {
                requests: Default::default(),
                session: Some("ses_u".into()),
                planned_session: None,
                project: Some("proj_u".into()),
                draft: Some("other window draft".into()),
                unsent: vec![Unsent::new("u1", "first unsent"), Unsent::new("u2", "second unsent")],
            },
            0,
        );
        let combined = autosave::union(vec![kept.clone()], [kept.clone(), extra.clone()]);
        assert_eq!(combined, [kept, extra]);

        // 3. The second row stays available for retry without touching the live chat.
        let tab_id = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: Some("ses_open".into()),
                    planned_session: None,
                    project: None,
                    unsent: vec![Unsent::new("k1", "already here")],
                },
                Some("live draft".into()),
            )
            .unwrap();
        let saved = Entry::opencode_chat(
            folder,
            false,
            OpenCodeChatRow {
                requests: Default::default(),
                session: Some("ses_open".into()),
                planned_session: None,
                project: None,
                draft: Some("restored draft".into()),
                unsent: vec![Unsent::new("k1", "already here"), Unsent::new("k2", "from disk")],
            },
            0,
        );
        app.restore_opencode(saved.clone());
        assert_eq!(app.restore.kept[0].opencode_chat, saved.opencode_chat);
        assert_eq!(app.tabs.list.len(), 1, "still only one tab for ses_open");
        let pane = app.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft().as_deref(), Some("live draft"));
        assert_eq!(pane.attach().unsent, [Unsent::new("k1", "already here")]);
    }

    #[test]
    fn opencode_chat_union_and_decode_never_clip_or_drop_past_limits() {
        use crate::opencode_chat::types::Unsent;

        let folder = std::env::temp_dir().join("cs-oc-merge-full");
        let part_a = "x".repeat(700 * 1024);
        let part_b = "y".repeat(700 * 1024);
        let unsent_a: Vec<Unsent> = (0..20).map(|i| Unsent::new(format!("a_{i}"), format!("msg a {i}"))).collect();
        let unsent_b: Vec<Unsent> = (0..20).map(|i| Unsent::new(format!("b_{i}"), format!("msg b {i}"))).collect();

        let kept = Entry::opencode_chat(
            folder.clone(),
            true,
            OpenCodeChatRow {
                requests: Default::default(),
                session: Some("ses_big".into()),
                planned_session: None,
                project: None,
                draft: Some(part_a.clone().into()),
                unsent: unsent_a,
            },
            0,
        );
        let extra = Entry::opencode_chat(
            folder,
            false,
            OpenCodeChatRow {
                requests: Default::default(),
                session: Some("ses_big".into()),
                planned_session: None,
                project: None,
                draft: Some(part_b.clone().into()),
                unsent: unsent_b,
            },
            0,
        );
        let combined = autosave::union(vec![kept.clone()], [extra.clone()]);
        assert_eq!(combined, [kept, extra]);
        assert_eq!(decode(&encode(combined.clone())), combined);
    }

    #[test]
    fn reopening_in_chat_without_saved_focus_keeps_current_claude_tab() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let claude = app.sessions[2].id.clone();
        app.restore.pending.push_back(Entry { active: true, ..entry(&claude) });
        app.begin_tab_restore(Instant::now());
        app.restore.pending.push_back(Entry::opencode(std::env::temp_dir(), false));
        app.restore_with_opencode(Instant::now(), true);
        assert_eq!(app.tabs.shown().unwrap().resume_id.as_ref(), Some(&claude));
        assert!(app.tabs.list[1].is_opencode_chat());
    }

    fn accept_launch_warning(app: &mut AppState) {
        assert!(matches!(
            app.dialog,
            Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::ReopenOpencodeTerminal(_), .. })
        ));
        crate::dialogs::click(app, Instant::now(), crate::dialogs::OK, 0.0);
    }

    #[test]
    fn manual_opencode_reopen_can_change_modes_but_keeps_drafts_and_unsent_in_chat() {
        use crate::opencode_chat::types::Unsent;
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();
        let chat = |id: &str, draft, unsent| {
            Entry::opencode_chat(
                folder.clone(),
                true,
                OpenCodeChatRow {
                    requests: Default::default(),
                    session: Some(id.into()),
                    planned_session: None,
                    project: None,
                    draft,
                    unsent,
                },
                0,
            )
        };
        app.restore.pending = [
            chat("ses_clean", None, vec![]),
            chat("ses_draft", Some("keep draft".into()), vec![]),
            chat("ses_unsent", None, vec![Unsent::new("msg_1", "keep message")]),
        ]
        .into();
        app.restore_with_opencode(Instant::now(), false);
        assert!(matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Confirm)));
        app.retry_opencode_lookup(app.tabs.list[0].id);
        accept_launch_warning(&mut app);
        assert_eq!(app.tabs.list[0].opencode_companion.as_deref(), Some("ses_clean"));
        assert_eq!(app.tabs.list[1].opencode_chat.as_ref().unwrap().draft().as_deref(), Some("keep draft"));
        assert_eq!(app.tabs.list[2].opencode_work().unsent, 1);

        app.restore.pending.push_back(Entry::opencode(folder, true));
        app.restore_with_opencode(Instant::now(), true);
        let tab = app.tabs.shown().unwrap();
        assert!(tab.is_opencode_chat());
        assert!(tab.opencode_chat_session().is_none(), "a folder alone cannot identify a session");
    }

    #[test]
    fn batch_reopen_keeps_each_pending_picker_hint_and_original_terminal_snapshot() {
        use crate::opencode_chat::types::{Command, LinkState, Port, SessionList, SessionSummary, Status, Update};
        use crate::opencode_chat_tab::DrawCtx;
        use crate::view::{Reading, look, opencode::OpenCodePane};
        use mdshared_ui::{
            gfx::{Gfx, Painter, Rect},
            host::KeyPress,
            keys::KeyName,
            theme::DARK,
        };
        use std::sync::{Arc, Mutex};
        struct PickerPort {
            updates: Mutex<Vec<Update>>,
            choices: Arc<Mutex<Vec<String>>>,
        }
        fn ready() -> Status {
            Status { link: LinkState::Ready { version: "2.5.1".into() }, ..Default::default() }
        }
        impl Port for PickerPort {
            fn send(&self, command: Command) -> bool {
                match command {
                    Command::ListSessions { request } => {
                        let rows = ["ses_A", "ses_B"].map(|id| SessionSummary {
                            id: id.into(),
                            title: id.into(),
                            updated: 1,
                            project: None,
                        });
                        self.updates.lock().unwrap().push(Update::Status(Box::new(Status {
                            sessions: Some(SessionList { request, rows: Ok(rows.into()) }),
                            ..ready()
                        })));
                    }
                    Command::CheckSession { session, .. } => self.choices.lock().unwrap().push(session),
                    _ => panic!("unexpected command"),
                }
                true
            }
            fn drain(&self) -> Vec<Update> {
                std::mem::take(&mut *self.updates.lock().unwrap())
            }
        }
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.scanned = true;
        let choices = Arc::new(Mutex::new(Vec::new()));
        let log = choices.clone();
        app.opencode_pane_factory = Some(Box::new(move |attach, _, _| {
            let port =
                PickerPort { updates: Mutex::new(vec![Update::Status(Box::new(ready()))]), choices: log.clone() };
            Box::new(OpenCodePane::with_attach(Box::new(port), attach, Default::default()))
        }));
        let original = ["ses_A", "ses_B"].map(|sid| Entry {
            opencode_companion: Some(sid.into()),
            ..Entry::opencode(std::env::temp_dir(), sid == "ses_A")
        });
        app.restore.pending = original.clone().into();
        let now = Instant::now();
        app.restore_with_opencode(now, true);
        assert_eq!(decode(&encode(snapshot(&app.tabs))), VecDeque::from(original.clone()));
        let ids = [app.tabs.list[0].id, app.tabs.list[1].id];
        let ctx = DrawCtx {
            now,
            mouse: (-1., -1.),
            focused: true,
            usage_open: false,
            motion: false,
            blink: None,
            diff: look::Diff::from_ansi(&app.term_colours.0.ansi),
            scheme: app.term_colours.0,
            reading: Reading::from_key(&app.win_file.chat_reading),
            high_contrast: false,
        };
        let mut bmp = mdshared_text::Bitmap::new(900, 700);
        let mut gfx = Gfx::new();
        for id in ids {
            app.show_tab(id);
            let pane = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap();
            pane.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.), &DARK, Rect::new(0., 0., 900., 700.), ctx);
            pane.drain(now);
        }
        for id in ids {
            app.show_tab(id);
            let pane = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap();
            let mut key = KeyPress { name: Some(KeyName::Enter), mods: Default::default(), text: None, repeat: true };
            pane.key(now, &key);
            key.repeat = false;
            pane.key(now, &key);
        }
        assert_eq!(*choices.lock().unwrap(), ["ses_A", "ses_B"]);
        app.show_tab(ids[0]);
        assert_eq!(rows(&app.tabs, true), original);
        app.apply_opencode_actions(ids[0], now, vec![crate::opencode_chat_tab::HostAction::OpenSession(None)]);
        assert_eq!(app.tabs.list.len(), 3, "New session opens a separate tab");
        let saved = snapshot(&app.tabs);
        assert!(saved[0].opencode_chat.is_some());
        assert_eq!(saved[1], original[1]);
    }

    fn wait_for_lookups(app: &mut AppState) {
        let deadline = Instant::now() + crate::opencode_chat::fake_server::TEST_TIMEOUT;
        while app.tabs.list.iter().any(|t| matches!(t.opencode_lookup, Some(TerminalLookup::Running(_)))) {
            assert!(Instant::now() < deadline);
            app.continue_paused_restore(Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn stalled_mixed_restore(active_a: bool, during: impl FnOnce(&mut AppState, [u64; 3])) {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT};
        use std::sync::{Arc, Mutex, mpsc};
        let dir = crate::testing::Scratch::created("oc-restore-order");
        let reg = dir.join("service.json");
        let server = FakeServer::start("private", "2.5.1");
        server.write_registration(&reg);
        let (entered, wait) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        server.on_next(
            "GET",
            "/api/session",
            ResponseAction::Gate {
                entered,
                release: Arc::new(Mutex::new(gate)),
                inner: Box::new(ResponseAction::Json { status: 200, body: json!({"data":[]}) }),
            },
        );
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let a = app.sessions[2].id.clone();
        let b = app.sessions[3].id.clone();
        app.restore.pending = [
            Entry { active: active_a, ..entry(&a) },
            Entry::opencode(dir.to_path_buf(), false),
            Entry { active: !active_a, ..entry(&b) },
        ]
        .into();
        app.restore.test_opencode_registration = Some(reg);
        app.restore_with_opencode(Instant::now(), false);
        wait.recv_timeout(TEST_TIMEOUT).unwrap();
        assert!(!app.restore.started);
        assert_eq!(app.tabs.list.len(), 3);
        assert_eq!(app.tabs.list[0].resume_id.as_ref(), Some(&a));
        assert_eq!(app.tabs.list[1].opencode.as_ref(), Some(&dir.to_path_buf()));
        assert_eq!(app.tabs.list[2].resume_id.as_ref(), Some(&b));
        let ids = std::array::from_fn(|i| app.tabs.list[i].id);
        assert_eq!(app.tabs.shown_id(), if active_a { ids[0] } else { ids[2] });
        during(&mut app, ids);
        let order: Vec<_> = app.tabs.list.iter().map(|t| t.id).collect();
        let selection = app.tabs.selection_gen();
        release.send(()).unwrap();
        wait_for_lookups(&mut app);
        assert!(app.tabs.list.iter().map(|t| t.id).eq(order));
        assert_eq!(app.tabs.selection_gen(), selection);
        if let Some(tab) = app.tabs.get(ids[1]) {
            assert!(tab.term.screen.row_text(0).contains("new session"));
            assert!(tab.pending_opencode.is_none());
        }
    }

    #[test]
    fn mixed_restore_preserves_order_and_user_focus_during_opencode_lookup() {
        stalled_mixed_restore(false, |app, [a, _, _]| app.show_tab(a));
    }

    #[test]
    fn mixed_restore_keeps_keyboard_focus_and_shortcuts_while_resolving() {
        stalled_mixed_restore(true, |app, [a, o, b]| {
            assert_eq!(app.tabs.shown_id(), a);
            assert_eq!(app.tabs.numbered(3 + usize::from(app.tabs.workers_tab)), Some(o));
            app.step_tab(true);
            assert_eq!(app.tabs.shown_id(), o);
            let tab = app.tabs.shown().unwrap();
            assert!(tab.term.screen.row_text(0).contains("Finding the session"));
            assert!(!tab.term.running());
            app.step_tab(true);
            assert_eq!(app.tabs.shown_id(), b);
        });
    }

    #[test]
    fn closing_claude_during_lookup_keeps_opencode_before_next_tab() {
        stalled_mixed_restore(true, |app, [a, o, b]| {
            app.close_tab_now(a);
            assert!(app.tabs.list.iter().map(|t| t.id).eq([o, b]));
        });
    }

    #[test]
    fn closing_resolving_opencode_drops_its_saved_row_and_lookup() {
        stalled_mixed_restore(true, |app, [a, o, b]| {
            app.close_tab_now(o);
            assert!(app.tabs.list.iter().map(|t| t.id).eq([a, b]));
            assert!(app.rows_to_save(snapshot(&app.tabs)).iter().all(|row| !row.opencode));
        });
    }

    #[test]
    fn quitting_during_lookup_saves_original_row_in_place_and_active_claude() {
        stalled_mixed_restore(true, |app, [a, o, b]| {
            let saved = app.rows_to_save(snapshot(&app.tabs));
            assert_eq!(saved.len(), 3);
            assert_eq!(saved[0].id, *app.tabs.get(a).unwrap().resume_id.as_ref().unwrap());
            assert_eq!(saved[1], app.tabs.get(o).unwrap().pending_opencode.as_ref().unwrap().row);
            assert_eq!(saved[2].id, *app.tabs.get(b).unwrap().resume_id.as_ref().unwrap());
            assert!(saved.iter().map(|r| r.active).eq([true, false, false]));
            assert_eq!(saved, app.rows_to_save(rows(&app.tabs, true)));
            let reopened = decode(&encode(saved.clone()));
            assert_eq!(reopened.len(), 3);
            assert_eq!(reopened[0].id, saved[0].id);
            assert_eq!(reopened[1], saved[1]);
            assert_eq!(reopened[2].id, saved[2].id);
            assert!(reopened.iter().map(|r| r.active).eq([true, false, false]));
            app.show_tab(o);
            let saved = app.rows_to_save(snapshot(&app.tabs));
            assert!(saved.iter().map(|r| r.active).eq([false, true, false]));
        });
    }

    #[test]
    fn claude_only_restore_keeps_order_and_active_tab() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let a = app.sessions[2].id.clone();
        let b = app.sessions[3].id.clone();
        app.restore.pending = [Entry { active: true, ..entry(&a) }, entry(&b)].into();
        app.begin_tab_restore(Instant::now());
        assert!(!app.restore.started);
        assert_eq!(app.tabs.list.len(), 2);
        assert_eq!(app.tabs.shown().unwrap().resume_id.as_ref(), Some(&a));
        app.step_tab(true);
        assert_eq!(app.tabs.shown().unwrap().resume_id.as_ref(), Some(&b));
    }

    #[test]
    fn claude_restores_before_stalled_opencode_page_and_lookup_times_out() {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;
        let dir = crate::testing::Scratch::created("oc-restore-stall");
        let reg = dir.join("service.json");
        let server = FakeServer::start("private", "2.5.1");
        server.write_registration(&reg);
        let (entered, wait) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        server.on_next(
            "GET",
            "/api/session",
            ResponseAction::Json {
                status: 200,
                body: json!({
                    "data":[{"id":"ses_a","location":{"directory":dir.to_path_buf()}}],
                    "cursor":{"next":"second"}
                }),
            },
        );
        server.on_next(
            "GET",
            "/api/session?cursor=second&limit=100",
            ResponseAction::Gate {
                entered,
                release: Arc::new(Mutex::new(gate)),
                inner: Box::new(ResponseAction::Json { status: 200, body: json!({"data":[]}) }),
            },
        );
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let id = app.sessions[2].id.clone();
        app.restore.pending = [Entry::opencode(dir.to_path_buf(), false), Entry { active: true, ..entry(&id) }].into();
        app.restore.test_opencode_registration = Some(reg);
        app.restore.test_opencode_budget = Some(Duration::from_secs(1));
        let start = Instant::now();
        app.restore_with_opencode(start, false);
        assert!(app.tabs.list.iter().any(|t| t.resume_id.as_deref() == Some(id.as_str())));
        wait.recv_timeout(TEST_TIMEOUT).unwrap();
        assert!(!app.restore.started);
        // The gate is not released before this loop ends, so only the lookup's budget can end it.
        while matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Running(_))) {
            assert!(start.elapsed() < TEST_TIMEOUT, "a page stalled the batch");
            app.continue_paused_restore(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(release);
        assert_eq!(app.tabs.list.len(), 2);
        assert_eq!(app.restore.retry_count(), 0);
        assert_eq!(app.tabs.shown().unwrap().resume_id.as_deref(), Some(id.as_str()));
        let terminal = app.tabs.list[0].id;
        assert!(matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Retry)));
        assert!(app.tabs.list[0].term.screen.row_text(0).contains("Enter to retry"));
        server.on_next("GET", "/api/session", ResponseAction::Json { status: 200, body: json!({"data":[]}) });
        // The retry is not about the budget: with the stall's 1 s, a loaded machine ran out of it
        // before the lookup's answer was drawn, and the lookup started again against a server with
        // no answer left (2026-12-17).
        app.restore.test_opencode_budget = Some(TEST_TIMEOUT);
        app.show_tab(terminal);
        app.term_key(
            Instant::now(),
            &mdshared_ui::host::KeyPress {
                name: Some(mdshared_ui::keys::KeyName::Enter),
                mods: Default::default(),
                text: None,
                repeat: false,
            },
        );
        wait_for_lookups(&mut app);
        assert_eq!(app.tabs.shown_id(), terminal);
        let row = app.tabs.list[0].term.screen.row_text(0);
        assert!(row.contains("new session"), "{row:?}, {:?}", app.toasts);
    }

    #[test]
    fn live_terminal_hint_does_not_shadow_saved_chat_or_its_draft() {
        for draft in [None, Some("keep my draft".into())] {
            let mut app = AppState::new(Source::Demo, None, Default::default());
            app.scanned = true;
            let folder = std::env::temp_dir();
            let terminal = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Session("ses_A".into())).unwrap();
            let chat = OpenCodeChatRow {
                requests: Default::default(),
                session: Some("ses_A".into()),
                planned_session: None,
                project: None,
                draft: draft.clone(),
                unsent: vec![],
            };
            app.restore.pending.push_back(Entry::opencode_chat(folder, true, chat, 0));
            app.restore_with_opencode(Instant::now(), true);
            assert_eq!(app.restore.retry_count(), 0);
            let shown = app.tabs.shown().unwrap();
            assert_ne!(shown.id, terminal);
            assert_eq!(shown.opencode_chat_session().as_deref(), Some("ses_A"));
            assert_eq!(shown.opencode_chat.as_ref().unwrap().draft(), draft);
        }
    }

    fn expire_held_lookup(app: &mut AppState) {
        use crate::opencode_chat::fake_server::TEST_TIMEOUT;
        let deadline = Instant::now() + TEST_TIMEOUT;
        while matches!(&app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Running(job)) if job.running()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        app.drain_opencode_lookups(Instant::now() + std::time::Duration::from_secs(6));
        wait_for_lookups(app);
    }

    fn folder_lookup(
        empty_first: bool,
    ) -> (crate::testing::Scratch, crate::opencode_chat::fake_server::FakeServer, AppState) {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction};
        let dir = crate::testing::Scratch::created("oc-auto-folder");
        let server = FakeServer::start("private", "2.5.1");
        let reg = dir.join("service.json");
        server.write_registration(&reg);
        let row = json!({"id":"ses_latest","projectID":"A","location":{"directory":dir.to_path_buf()},"time":{"updated":100}});
        if empty_first {
            server.on_next("GET", "/api/session", ResponseAction::Json { status: 200, body: json!({"data":[]}) });
        }
        server.on_next("GET", "/api/session", ResponseAction::Json { status: 200, body: json!({"data":[row]}) });
        server.on("GET", "/api/session/ses_latest", move |_| ResponseAction::Json {
            status: 200,
            body: json!({"data":row}),
        });
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        app.win_file.restore_tabs = RestoreTabs::Always;
        app.restore.test_opencode_registration = Some(reg);
        (dir, server, app)
    }

    #[test]
    fn confirmation_and_expiry_reject_project_change_in_same_folder() {
        use crate::opencode_chat::fake_server::ResponseAction;
        for automatic in [true, false] {
            let (dir, server, mut app) = folder_lookup(false);
            for project in ["A", "B"] {
                server.on_next("GET", "/api/session/ses_latest", ResponseAction::Json {
                    status: 200,
                    body: json!({"data":{"id":"ses_latest","projectID":project,"location":{"directory":dir.to_path_buf()}}}),
                });
            }
            let row = Entry::opencode(dir.to_path_buf(), true);
            if automatic {
                app.restore.pending.push_back(row);
                assert!(app.restore_tabs_if_always(Instant::now()));
                wait_for_lookups(&mut app);
                let tab = app.tabs.shown().unwrap();
                assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
                app.retry_opencode_lookup(tab.id);
                accept_launch_warning(&mut app);
                wait_for_lookups(&mut app);
            } else {
                app.restore_opencode(row);
                expire_held_lookup(&mut app);
            }
            assert!(matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Retry)));
            assert_eq!(server.requests().iter().filter(|r| r.path == "/api/session/ses_latest").count(), 2);
        }
    }

    #[test]
    fn expired_empty_lookup_lists_again_and_keeps_automatic_confirmation() {
        for automatic in [true, false] {
            let (dir, server, mut app) = folder_lookup(true);
            app.restore.automatic = automatic;
            app.restore_opencode(Entry::opencode(dir.to_path_buf(), true));
            expire_held_lookup(&mut app);
            assert_eq!(server.requests().iter().filter(|r| r.path == "/api/session").count(), 2);
            let tab = &app.tabs.list[0];
            assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
            assert!(tab.opencode_companion.is_none());
        }
    }

    #[test]
    fn unlaunched_candidate_is_not_a_started_with_hint() {
        let (dir, _server, mut app) = folder_lookup(false);
        app.restore.pending.push_back(Entry::opencode(dir.to_path_buf(), true));
        assert!(app.restore_tabs_if_always(Instant::now()));
        wait_for_lookups(&mut app);
        let tab = app.tabs.shown().unwrap();
        assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
        assert!(tab.opencode_companion.is_none());
        assert_eq!(tab.opencode_chat_action(), Some("Browse sessions in Switch's chat…"));
        app.retry_opencode_lookup(tab.id);
        accept_launch_warning(&mut app);
        wait_for_lookups(&mut app);
        let tab = app.tabs.shown().unwrap();
        assert_eq!(tab.opencode_companion.as_deref(), Some("ses_latest"));
        assert_eq!(tab.opencode_chat_action(), Some(crate::actions::OPEN_CHAT_LABEL));
    }

    #[test]
    fn automatic_folder_restore_waits_for_confirmation_before_exact_launch() {
        let (dir, server, mut app) = folder_lookup(false);
        app.restore.pending.push_back(Entry::opencode(dir.to_path_buf(), true));
        assert!(app.restore_tabs_if_always(Instant::now()));
        wait_for_lookups(&mut app);
        let tab = app.tabs.shown().unwrap();
        assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
        assert!(tab.term.screen.row_text(0).contains("Press Enter"));
        assert!(snapshot(&app.tabs)[0].opencode_companion.is_none());
        app.term_key(
            Instant::now(),
            &mdshared_ui::host::KeyPress {
                name: Some(mdshared_ui::keys::KeyName::Enter),
                mods: Default::default(),
                text: None,
                repeat: false,
            },
        );
        accept_launch_warning(&mut app);
        wait_for_lookups(&mut app);
        assert!(app.tabs.shown().unwrap().term.screen.row_text(0).contains("--session ses_latest"));
        assert_eq!(server.requests().iter().filter(|r| r.path == "/api/session/ses_latest").count(), 2);
    }

    #[test]
    fn stale_terminal_result_rechecks_moved_session_before_launch() {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction};
        let dir = crate::testing::Scratch::created("oc-expired-result");
        let server = FakeServer::start("private", "2.5.1");
        let reg = dir.join("service.json");
        server.write_registration(&reg);
        for folder in [dir.to_path_buf(), dir.join("moved")] {
            server.on_next(
                "GET",
                "/api/session/ses_known",
                ResponseAction::Json {
                    status: 200,
                    body: json!({"data":{"id":"ses_known","location":{"directory":folder}}}),
                },
            );
        }
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.scanned = true;
        app.restore.test_opencode_registration = Some(reg);
        // Hold completion as a restore confirmation would, then advance beyond the budget.
        app.restore_opencode(Entry {
            opencode_companion: Some("ses_known".into()),
            ..Entry::opencode(dir.to_path_buf(), true)
        });
        expire_held_lookup(&mut app);
        assert!(matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Retry)));
        assert_eq!(server.requests().iter().filter(|r| r.path == "/api/session/ses_known").count(), 2);
    }

    #[test]
    fn restore_does_not_reserve_a_hidden_terminal_session() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        let first = app
            .open_opencode_tab(std::path::Path::new("atlas"), crate::opencode_tab::Start::Session("ses_a".into()))
            .unwrap();
        let other = app.open_opencode_tab(std::path::Path::new("atlas"), crate::opencode_tab::Start::Fresh).unwrap();
        assert!(app.tabs.get(first).unwrap().reserves_session("ses_a", app.tabs.get(other).unwrap()));
        app.flip_opencode(first);
        assert!(!app.tabs.get(first).unwrap().reserves_session("ses_a", app.tabs.get(other).unwrap()));
    }

    #[test]
    fn earlier_split_terminal_wins_duplicate_in_both_lookup_orders() {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT};
        use std::sync::{Arc, Mutex, mpsc};

        for exact_first in [true, false] {
            let dir = crate::testing::Scratch::created("oc-duplicate-order");
            let folder = dir.to_path_buf();
            let server = FakeServer::start("private", "2.5.1");
            let reg = dir.join("service.json");
            server.write_registration(&reg);
            let row = json!({"id":"ses_latest","location":{"directory":folder},"time":{"updated":100}});
            let gate = |path: &str, body| {
                let (entered, wait) = mpsc::channel();
                let (release, receiver) = mpsc::channel();
                server.on_next(
                    "GET",
                    path,
                    ResponseAction::Gate {
                        entered,
                        release: Arc::new(Mutex::new(receiver)),
                        inner: Box::new(ResponseAction::Json { status: 200, body }),
                    },
                );
                (wait, release)
            };
            // The list is gated, so the first metadata request must be the exact row's.
            let (list, release_list) = gate("/api/session", json!({"data":[row]}));
            let (exact, release_exact) = gate("/api/session/ses_latest", json!({"data":row}));
            // The folder lookup verifies the session, then confirmation verifies it again.
            for _ in 0..2 {
                server.on_next(
                    "GET",
                    "/api/session/ses_latest",
                    ResponseAction::Json { status: 200, body: json!({"data":row}) },
                );
            }
            let mut app = AppState::new(Source::Demo, None, Default::default());
            app.apply_scan(crate::demo::scan(&app.config));
            let claude = app.sessions[2].id.clone();
            let panes = json!({"tree":{"axis":"right","ratio":0.5,"a":0,"b":1},"folders":[folder],"focus":0});
            app.restore.pending = [
                Entry { panes: Some(panes), ..Entry::opencode(folder.clone(), false) },
                Entry { active: true, ..entry(&claude) },
                Entry { opencode_companion: Some("ses_latest".into()), ..Entry::opencode(folder, false) },
            ]
            .into();
            app.restore.test_opencode_registration = Some(reg);
            app.restore_with_opencode(Instant::now(), false);
            list.recv_timeout(TEST_TIMEOUT).unwrap();
            exact.recv_timeout(TEST_TIMEOUT).unwrap();
            let first = app.tabs.list[0].id;
            let (early, late, index) =
                if exact_first { (release_exact, release_list, 2) } else { (release_list, release_exact, 0) };
            early.send(()).unwrap();
            let deadline = Instant::now() + TEST_TIMEOUT;
            while matches!(&app.tabs.list[index].opencode_lookup, Some(TerminalLookup::Running(job)) if job.running()) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            app.continue_paused_restore(Instant::now());
            assert_eq!(app.tabs.shown().unwrap().resume_id.as_ref(), Some(&claude));
            assert!(app.tabs.list[2].opencode_lookup.is_some());
            assert!(app.tabs.list[0].opencode_lookup.is_some());
            late.send(()).unwrap();
            wait_for_lookups(&mut app);
            assert_eq!(app.tabs.list.len(), 2);
            assert_eq!(app.tabs.list[0].id, first);
            assert!(matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Confirm)));
            app.retry_opencode_lookup(first);
            assert_eq!(app.tabs.active, Some(first));
            accept_launch_warning(&mut app);
            wait_for_lookups(&mut app);
            assert!(app.tabs.list[0].panes.is_split());
            assert_eq!(app.tabs.list[0].opencode_companion.as_deref(), Some("ses_latest"));
            assert_eq!(app.tabs.list[1].resume_id.as_ref(), Some(&claude));
            assert!(!app.toasts.is_empty());
        }
    }

    #[test]
    fn opencode_resolves_continue_before_launch_and_skips_duplicate_in_either_order() {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction};
        let dir = crate::testing::Scratch::created("opencode-restore");
        let server = FakeServer::start("private", "2.5.1");
        let registration = dir.join("service.json");
        server.write_registration(&registration);
        let folder = dir.to_path_buf();
        let row = json!({"id":"ses_latest","projectID":"proj","time":{"updated":100},"location":{"directory":folder}});
        let latest = row.clone();
        server.on("GET", "/api/session", move |_| ResponseAction::Json { status: 200, body: json!({"data":[latest]}) });
        server.on("GET", "/api/session/ses_latest", move |_| ResponseAction::Json {
            status: 200,
            body: json!({"data":row}),
        });
        for reverse in [true, false] {
            for draft in [None, Some("only draft".into())] {
                let mut app = AppState::new(Source::Demo, None, Default::default());
                app.scanned = true;
                app.restore.test_opencode_registration = Some(registration.clone());
                let mut entries = [
                    Entry::opencode(folder.clone(), true),
                    Entry::opencode_chat(
                        folder.clone(),
                        false,
                        OpenCodeChatRow {
                            requests: Default::default(),
                            session: Some("ses_latest".into()),
                            planned_session: None,
                            project: Some("proj".into()),
                            draft: draft.clone(),
                            unsent: vec![],
                        },
                        0,
                    ),
                ];
                if reverse {
                    entries.reverse();
                }
                app.restore.pending = entries.into();
                app.restore_with_opencode(Instant::now(), false);
                wait_for_lookups(&mut app);
                assert_eq!(app.restore.retry_count(), 0);
                assert_eq!(app.tabs.list.len(), 1);
                let tab = app.tabs.shown().unwrap();
                if draft.is_some() {
                    assert_eq!(tab.opencode_chat.as_ref().unwrap().draft(), draft);
                } else {
                    assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
                    app.retry_opencode_lookup(tab.id);
                    accept_launch_warning(&mut app);
                    wait_for_lookups(&mut app);
                    let tab = app.tabs.shown().unwrap();
                    assert_eq!(tab.opencode_companion.as_deref(), Some("ses_latest"));
                    assert!(tab.term.screen.row_text(0).contains("--session ses_latest"));
                }
                assert!(!app.toasts.is_empty());
            }
        }
        assert!(server.requests().iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn terminal_hint_always_gets_a_picker_beside_its_saved_chat_in_either_order() {
        for reverse in [true, false] {
            let mut app = AppState::new(Source::Demo, None, Default::default());
            app.scanned = true;
            let folder = std::env::temp_dir();
            let a = folder.join("left");
            let b = folder.join("right");
            app.open_opencode_chat_tab(
                crate::opencode_chat::types::Attach {
                    folder: folder.clone(),
                    session: Some("ses_split".into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            let id = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Session("ses_split".into())).unwrap();
            app.restore_panes(
                id,
                &json!({
                    "tree":{"axis":"right","ratio":0.3,"a":0,"b":{"axis":"down","ratio":0.6,"a":1,"b":2}},
                    "folders":[a,b],"focus":2
                }),
            );
            app.restore.pending = decode(&encode(snapshot(&app.tabs)));
            if reverse {
                app.restore.pending.swap(0, 1);
            }
            app.tabs.list.clear();
            app.tabs.active = None;
            app.restore_with_opencode(Instant::now(), true);
            assert_eq!(app.tabs.list.len(), 4);
            assert!(app.tabs.shown().unwrap().pending_opencode.is_some());
            assert!(app.tabs.shown().unwrap().opencode_chat_session().is_none());
            assert_eq!(app.tabs.list.iter().filter(|t| t.owns_opencode_chat("ses_split")).count(), 1);
            assert!(app.tabs.shown().unwrap().is_opencode_chat());
            let shells: Vec<_> = app
                .tabs
                .list
                .iter()
                .filter(|tab| tab.opencode.is_none())
                .map(|tab| tab.folder.clone().unwrap())
                .collect();
            assert_eq!(shells, [a, b]);
        }
    }

    #[test]
    fn companion_reopen_keeps_terminal_unless_chat_is_chosen() {
        use crate::state::Target;
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::{Gfx, Painter};
        for setting in [false, true] {
            for choice in [None, Some(!setting)] {
                let mut app = AppState::new(Source::Demo, None, Default::default());
                app.apply_scan(crate::demo::scan(&app.config));
                app.config.opencode_chat = setting;
                let mut row = Entry::opencode(app.sessions[0].cwd.clone(), true);
                row.opencode_companion = Some("ses_known".into());
                if choice.is_some() {
                    app.restore.deferred.push_back(row);
                } else {
                    app.restore.pending.push_back(row);
                }
                let mut bmp = Bitmap::new(800, 48);
                let mut gfx = Gfx::new();
                app.draw_tab_restore(&mut Painter::new(&mut bmp, &mut gfx, 1.0), 0.0, 800.0);
                for chat in [true, false] {
                    assert!(app.rect_of(Target::RestoreOpenCode { chat }).is_some());
                }
                if let Some(chat) = choice {
                    app.restore_with_opencode(Instant::now(), chat);
                } else {
                    app.begin_tab_restore(Instant::now());
                }
                let tab = app.tabs.shown().unwrap();
                assert_eq!(tab.is_opencode_chat(), choice.unwrap_or(false));
                if tab.is_opencode_chat() {
                    assert!(tab.opencode_chat_session().is_none(), "confirm the terminal's launch ID in the picker");
                } else {
                    assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
                    let id = tab.id;
                    app.retry_opencode_lookup(id);
                    accept_launch_warning(&mut app);
                    assert_eq!(app.tabs.get(id).unwrap().opencode_companion.as_deref(), Some("ses_known"));
                }
                assert!(app.restore.opencode_choice.is_none());
            }
        }
    }

    #[test]
    fn companion_terminal_keeps_exact_session_and_is_offered_not_launched_at_restart() {
        use crate::opencode_chat::types::Attach;

        let folder = std::env::temp_dir().join("cs-oc-companion-save");
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));

        // Open a native OpenCode chat and its companion terminal, then close the native chat.
        let chat_id = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: Some("ses_comp_99".into()),
                    planned_session: None,
                    project: None,
                    unsent: vec![],
                },
                None,
            )
            .unwrap();
        app.open_opencode_terminal_now(chat_id, "ses_comp_99", &folder);
        app.close_tab_now(chat_id);
        assert_eq!(app.tabs.list.len(), 1, "only the companion terminal remains");

        // Snapshot + encode keeps the exact session id and remains readable by older Switch.
        let saved = snapshot(&app.tabs);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].opencode_companion.as_deref(), Some("ses_comp_99"));
        let json_text = encode(saved.clone());
        let raw: Vec<Value> = serde_json::from_str(&json_text).unwrap();
        assert_eq!(raw[0]["kind"], "opencode");
        assert_eq!(raw[0]["mode"], "terminal");
        assert_eq!(raw[0]["sessionID"], "ses_comp_99");
        assert_eq!(raw[0]["folder"], folder.to_string_lossy().as_ref());
        assert_eq!(decode(&json_text), saved);

        // Restart with automatic restore enabled: companion terminal must be OFFERED, never launched.
        let mut next = AppState::new(Source::Demo, None, Default::default());
        next.win_file.restore_tabs = RestoreTabs::Always;
        next.apply_scan(crate::demo::scan(&next.config));
        next.restore.pending = decode(&json_text);
        assert!(!next.restore_tabs_if_always(Instant::now()), "companion terminal must not auto-launch");
        assert!(next.tabs.list.is_empty(), "no tab started without a click");
        assert!(next.restore.pending.is_empty());
        assert_eq!(next.restore.retry_count(), 1, "companion terminal is offered for manual reopen");

        // Clicking Reopen opens the exact saved session (not `--continue`).
        next.begin_tab_restore(Instant::now());
        assert_eq!(next.tabs.list.len(), 1);
        assert!(matches!(next.tabs.list[0].opencode_lookup, Some(TerminalLookup::Confirm)));
        next.retry_opencode_lookup(next.tabs.list[0].id);
        accept_launch_warning(&mut next);
        let tab = &next.tabs.list[0];
        assert_eq!(tab.opencode_companion.as_deref(), Some("ses_comp_99"));
        assert!(tab.term.screen.row_text(0).contains("--session ses_comp_99"));

        // Legacy rows (no mode/sessionID) keep their exact old decode and auto-restore path.
        let legacy_json = encode([Entry::opencode(folder, true)]);
        assert!(!legacy_json.contains("\"mode\""));
        assert!(!legacy_json.contains("\"sessionID\""));
        let legacy_decoded = decode(&legacy_json);
        assert_eq!(legacy_decoded.len(), 1);
        assert_eq!(legacy_decoded[0].opencode_companion, None);
        let mut legacy_app = AppState::new(Source::Demo, None, Default::default());
        legacy_app.win_file.restore_tabs = RestoreTabs::Always;
        legacy_app.apply_scan(crate::demo::scan(&legacy_app.config));
        legacy_app.restore.pending = legacy_decoded;
        assert!(legacy_app.restore_tabs_if_always(Instant::now()), "legacy OpenCode row keeps old behavior");
        assert_eq!(legacy_app.tabs.list.len(), 1);
        assert_eq!(legacy_app.tabs.list[0].opencode_companion, None);
        assert!(legacy_app.tabs.list[0].term.screen.row_text(0).contains("new session"));
    }

    #[test]
    fn planned_session_and_cancelling_entries_round_trip_in_saved_rows() {
        use crate::opencode_chat::types::{Attach, Command, Outgoing, Port, SendState, Status, Unsent, Update};
        use crate::view::opencode::OpenCodePane;

        struct StaticPort(std::sync::Mutex<Vec<Update>>);
        impl Port for StaticPort {
            fn send(&self, _command: Command) -> bool {
                true
            }
            fn drain(&self) -> Vec<Update> {
                std::mem::take(&mut *self.0.lock().unwrap())
            }
        }

        let folder = std::env::temp_dir().join("cs-oc-planned-cancelling");
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));

        app.opencode_pane_factory = Some(Box::new(|attach, draft, _wake| {
            let st = Status {
                outgoing: vec![Outgoing {
                    id: "msg_c1".into(),
                    text: "cancel in flight".into(),
                    state: SendState::Cancelling,
                }],
                ..Status::default()
            };
            let port = Box::new(StaticPort(std::sync::Mutex::new(vec![Update::Status(Box::new(st))])));
            Box::new(OpenCodePane::with_attach(port, attach, draft.unwrap_or_default()))
        }));
        let _id = app
            .open_opencode_chat_tab(
                Attach {
                    folder: folder.clone(),
                    session: None,
                    planned_session: Some("ses_planned_42".into()),
                    project: None,
                    unsent: vec![],
                },
                None,
            )
            .unwrap();
        app.opencode_pane_factory = None;

        let saved = snapshot(&app.tabs);
        assert_eq!(saved.len(), 1);
        let oc = saved[0].opencode_chat.as_ref().unwrap();
        assert_eq!(oc.session, None);
        assert_eq!(oc.planned_session.as_deref(), Some("ses_planned_42"));
        assert_eq!(oc.unsent, vec![Unsent { id: "msg_c1".into(), text: "cancel in flight".into(), cancelling: true }]);

        let json_text = encode(saved.clone());
        let raw: Vec<Value> = serde_json::from_str(&json_text).unwrap();
        assert_eq!(raw[0]["plannedSessionID"], "ses_planned_42");
        assert_eq!(raw[0]["unsent"][0]["cancelling"], true);
        assert_eq!(decode(&json_text), saved);
    }

    #[test]
    fn never_keeps_unconfirmed_update_picker_with_hint_and_split_until_chosen() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.scanned = true;
        app.win_file.restore_tabs = RestoreTabs::Never;
        let folder = std::env::temp_dir();
        let row = Entry {
            offered: offer::UPDATE_RETRY,
            opencode_companion: Some("ses_hint".into()),
            panes: Some(json!({"tree":{"axis":"right","ratio":0.5,"a":0,"b":1},"folders":[folder],"focus":0})),
            ..Entry::opencode(folder, true)
        };
        app.restore.deferred.push_back(row.clone());
        app.restore_with_opencode(Instant::now(), true);
        let picker = app.tabs.shown().unwrap();
        assert!(picker.is_opencode_chat());
        let id = picker.id;
        assert_eq!(decode(&encode(app.update_retry_rows())), [row]);
        app.apply_opencode_actions(id, Instant::now(), vec![crate::opencode_chat_tab::HostAction::OpenSession(None)]);
        assert!(app.update_retry_rows().is_empty());
    }

    #[test]
    fn never_preserves_update_retry_during_lookup_and_after_failure() {
        use crate::opencode_chat::fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT};
        use std::sync::{Arc, Mutex, mpsc};

        let dir = crate::testing::Scratch::created("oc-update-retry");
        let root = dir.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root.clone() });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let server = FakeServer::start("private", "2.5.1");
        let reg = dir.join("service.json");
        server.write_registration(&reg);
        let (entered, wait) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        server.on_next(
            "GET",
            "/api/session/ses_retry",
            ResponseAction::Gate {
                entered,
                release: Arc::new(Mutex::new(gate)),
                inner: Box::new(ResponseAction::Json { status: 404, body: json!({}) }),
            },
        );
        let saved = Entry {
            offered: offer::UPDATE_RETRY,
            opencode_companion: Some("ses_retry".into()),
            ..Entry::opencode(root, true)
        };
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.source = disk.clone();
        app.win_file.restore_tabs = RestoreTabs::Never;
        app.scanned = true;
        app.restore.test_opencode_registration = Some(reg);
        app.restore.deferred.push_back(saved.clone());
        app.restore_with_opencode(Instant::now(), false);
        wait.recv_timeout(TEST_TIMEOUT).unwrap();
        let expected = VecDeque::from([saved]);
        let check = |app: &mut AppState| {
            app.autosave_tabs().unwrap();
            assert_eq!(decode(&std::fs::read_to_string(&file).unwrap()), expected);
            app.save_tab_restore().unwrap();
            let mut next = AppState::new(Source::Demo, None, Default::default());
            next.source = disk.clone();
            next.win_file.restore_tabs = RestoreTabs::Never;
            next.load_tab_restore();
            assert_eq!(next.restore.deferred, expected);
        };
        check(&mut app);
        release.send(()).unwrap();
        wait_for_lookups(&mut app);
        assert!(matches!(app.tabs.list[0].opencode_lookup, Some(TerminalLookup::Retry)));
        check(&mut app);
        app.close_tab_now(app.tabs.list[0].id);
        assert!(app.update_retry_rows().is_empty());
    }

    #[test]
    fn companion_row_after_update_restart_with_restore_never_stays_update_retry_and_clears_restart_marker() {
        let scratch = crate::testing::Scratch::new("cs-companion-update-never");
        let root = scratch.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root.clone() });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();

        let companion = Entry { opencode_companion: Some("ses_upd_comp".into()), ..Entry::opencode(root, true) };
        let initial_text = encode([companion]);
        std::fs::write(&file, &initial_text).unwrap();
        restart::write(&file, std::time::SystemTime::now()).unwrap();
        assert!(restart::pending(&file, std::time::SystemTime::now()));

        // Simulate restarted process after a Switch update with RestoreTabs::Never.
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.source = disk.clone();
        app.win_file.restore_tabs = RestoreTabs::Never;
        app.restore.after_update = true;
        app.restore.restarted = true;
        app.apply_scan(crate::demo::scan(&app.config));
        app.load_tab_restore();
        assert_eq!(app.restore.pending.len(), 1);

        // Refuse a competing snapshot first. The restart marker and companion must survive.
        std::fs::write(&file, "[]").unwrap();
        let now = Instant::now();
        assert!(!app.restore_tabs_if_always(now));
        assert!(app.info.is_some());
        assert!(app.restore.after_update && app.restore.restarted);
        assert!(restart::pending(&file, std::time::SystemTime::now()));
        assert_eq!(app.restore.pending.len(), 1);
        assert!(app.restore.deferred.is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");

        std::fs::write(&file, &initial_text).unwrap();
        assert!(!app.restore_tabs_if_always(now));
        assert!(app.restore.after_update, "do not retry on every event while the write is blocked");

        // restore_tabs_if_always must NOT launch the companion, must defer it as UPDATE_RETRY
        // (not MANUAL), must clear after_update + restarted, and must delete terminal-tabs.restart.
        let now = now + autosave::SAFETY;
        assert!(!app.restore_tabs_if_always(now), "companion must be offered, never auto-launched");
        assert!(app.tabs.list.is_empty());
        assert!(!app.restore.after_update, "update restore finished when no tabs auto-open");
        assert!(!app.restore.restarted, "restart bookkeeping completed");
        assert!(
            !file.with_file_name("terminal-tabs.restart").exists(),
            "terminal-tabs.restart marker must be cleared immediately"
        );
        assert_eq!(app.restore.deferred.len(), 1);
        assert_eq!(app.restore.deferred[0].offered, offer::UPDATE_RETRY, "kept as UPDATE_RETRY under Never");

        // Subsequent autosave under RestoreTabs::Never must preserve the UPDATE_RETRY companion row!
        app.checkpoint_input(now);
        let on_disk = decode(&std::fs::read_to_string(&file).unwrap());
        assert_eq!(on_disk.len(), 1, "autosave under Never must not wipe the deferred UPDATE_RETRY companion");
        assert_eq!(on_disk[0].opencode_companion.as_deref(), Some("ses_upd_comp"));
        assert_eq!(on_disk[0].offered, offer::UPDATE_RETRY);

        // Next ordinary startup under RestoreTabs::Never still loads the companion as a manual offer.
        let mut next = AppState::new(Source::Demo, None, Default::default());
        next.source = disk;
        next.win_file.restore_tabs = RestoreTabs::Never;
        next.load_tab_restore();
        assert_eq!(next.restore.retry_count(), 1, "companion offer survives next restart under Never");
        assert_eq!(next.restore.deferred[0].opencode_companion.as_deref(), Some("ses_upd_comp"));
    }

    #[test]
    fn update_save_preserves_the_companion_offer_after_the_restart_marker_expires() {
        let scratch = crate::testing::Scratch::new("cs-companion-expired-marker");
        let root = scratch.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root.clone() });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut old = AppState::new(Source::Demo, None, Default::default());
        let id = old.tabs.open(
            NewTab { label: "OpenCode".into(), color: [0; 3], session: None, account: None },
            Term::empty(old.grid),
        );
        let companion = old.tabs.get_mut(id).unwrap();
        companion.opencode = Some(root);
        companion.opencode_companion = Some("ses_update_once".into());
        old.source = disk.clone();
        old.win_file.restore_tabs = RestoreTabs::Never;
        old.switch_update.restarting = true;
        old.save_tab_restore().unwrap();
        let at = std::time::SystemTime::now();
        restart::write(&file, at).unwrap();

        // Simulate the replacement crashing before it can prepare its own deferred write.
        assert!(!restart::pending(&file, at + restart::PENDING));
        let mut next = AppState::new(Source::Demo, None, Default::default());
        next.source = disk;
        next.win_file.restore_tabs = RestoreTabs::Never;
        next.load_tab_restore();
        assert!(next.tabs.list.is_empty());
        assert!(next.restore.pending.is_empty());
        assert_eq!(next.restore.retry_count(), 1);
        assert_eq!(next.restore.deferred[0].opencode_companion.as_deref(), Some("ses_update_once"));
        next.dismiss_tab_restore();
        assert!(decode(&std::fs::read_to_string(file).unwrap()).is_empty());
    }
}

#[cfg(test)]
pub(crate) fn round_trip_opencode_draft(draft: DraftText) -> DraftText {
    let mut pictures = pictures::Files::new();
    let mut row = read_chat(&json!({}), &pictures);
    row.draft = Some(draft);
    let mut value = json!({});
    write_chat(&mut value, &row, &mut pictures);
    read_chat(&value, &pictures).draft.unwrap()
}

#[cfg(test)]
#[test]
fn paste_card_saved_draft_and_terminal_round_trip_keep_original_bytes() {
    use crate::opencode_chat::types::{Attach, Command, Port, Update};
    use crate::opencode_chat_tab::HostAction;
    use crate::view::opencode::OpenCodePane;
    struct Quiet;
    impl Port for Quiet {
        fn send(&self, _: Command) -> bool {
            false
        }
        fn drain(&self) -> Vec<Update> {
            Vec::new()
        }
    }
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    app.opencode_pane_factory = Some(Box::new(|attach, draft, _| {
        Box::new(OpenCodePane::with_attach(Box::new(Quiet), attach, draft.unwrap_or_default()))
    }));
    let attach = Attach { folder: app.sessions[0].cwd.clone(), session: Some("ses_flip".into()), ..Default::default() };
    let prefix = "Review 🌲 ";
    let shown = "1\r\n2\u{7}\r\n3\r\n4";
    let body = "a\r\nb\u{1b}\r\nc\r\nd";
    let mut draft = DraftText {
        prompt: format!("{prefix}{shown}").into(),
        shown: std::iter::once(prefix.len()..prefix.len() + shown.len()).collect(),
    };
    let wire: Value = serde_json::from_str(
        include_str!("../../../crates/opencode/tests/fixtures/2.5.1/pictures.jsonl").lines().next().unwrap(),
    )
    .unwrap();
    draft.prompt.pictures = PromptText::read(&wire["req"]).pictures;
    let id = app.open_opencode_chat_tab(attach.clone(), Some(draft)).unwrap();
    let now = Instant::now();
    let pane = app.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.paste(now, body, None);
    let expected = pane.draft().unwrap();
    assert_eq!(expected.prompt.full, format!("{prefix}{shown}{body}"));
    assert_eq!(&expected[expected.shown[0].clone()], shown);
    assert_eq!(expected.prompt.pastes.len(), 1);
    assert_eq!(&expected[expected.prompt.pastes[0].clone()], body);

    let mut pictures = pictures::Files::new();
    let text = encode_with(snapshot(&app.tabs), &mut pictures);
    assert!(!text.contains("base64") && text.contains("pictureSha256"));
    let saved = decode_with(&text, &pictures);
    let (saved_attach, draft) = saved[0].saved_chat().unwrap();
    let restored = OpenCodePane::with_attach(Box::new(Quiet), saved_attach, draft.unwrap());
    assert_eq!(crate::opencode_chat_tab::ChatPane::draft(&restored).as_ref(), Some(&expected));
    app.flip_opencode(id);
    crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    assert!(!app.tabs.shown().unwrap().is_opencode_chat());
    let text = encode_with(snapshot(&app.tabs), &mut pictures);
    assert_eq!(decode_with(&text, &pictures)[0].parked(), Some((attach, Some(expected.clone()))));
    app.flip_opencode(id);
    app.apply_opencode_actions(
        id,
        now,
        vec![HostAction::OpenSession(Some(SessionTarget { id: "ses_flip".into(), project: None }))],
    );
    let chat = app.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(chat.draft(), Some(expected));
}

#[cfg(test)]
#[test]
fn flip_preserves_slot_shell_draft_and_unsent_across_restore() {
    use crate::opencode_chat::types::{Attach, SessionTarget, Unsent};
    use crate::opencode_chat_tab::HostAction;
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let folder = app.sessions[0].cwd.clone();
    let attach = Attach {
        folder: folder.clone(),
        session: Some("ses_flip".into()),
        unsent: vec![Unsent::new("msg_first", "unsent")],
        ..Default::default()
    };
    let id = app.open_opencode_chat_tab(attach.clone(), Some("taken back".into())).unwrap();
    app.flip_opencode(id);
    assert!(app.tabs.shown().unwrap().is_opencode_chat());
    crate::dialogs::click(&mut app, Instant::now(), crate::dialogs::OK, 0.0);
    assert_eq!(app.tabs.active, Some(id));
    let rows = decode(&encode(snapshot(&app.tabs)));
    let row = &rows[0];
    assert!(!row.reopens_in_chat(None));
    assert_eq!(row.parked(), Some((attach, Some("taken back".into()))));
    let tab = app.tabs.get_mut(id).unwrap();
    let pid = tab.panes.split(crate::panes::Axis::Right, Term::empty(app.grid)).unwrap();
    tab.panes.folders.push((pid, folder.clone()));
    app.flip_opencode(id);
    let tab = app.tabs.shown().unwrap();
    assert!(tab.opencode_chat_session().is_none());
    assert!(tab.panes.is_split());
    assert_eq!(tab.opencode_companion.as_deref(), Some("ses_flip"));
    app.apply_opencode_actions(
        id,
        Instant::now(),
        vec![HostAction::OpenSession(Some(SessionTarget { id: "ses_flip".into(), project: None }))],
    );
    assert_eq!(app.tabs.active, Some(id));
    assert_eq!(app.tabs.list[0].id, id);
    assert_eq!(app.tabs.list[1].folder.as_ref(), Some(&folder));
    let chat = app.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(chat.draft().as_deref(), Some("taken back"));
    assert_eq!(chat.attach().unsent[0].text.full, "unsent");
    assert!(decode(&encode(snapshot(&app.tabs)))[0].reopens_in_chat(None));
}
