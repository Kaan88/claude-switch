//! Find, hide, and restore duplicates from the session list on background workers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use claude_switch_core::delete::Bin;
use claude_switch_core::duplicates::hidden::{self, Record};
use claude_switch_core::duplicates::{self, Entry, FileKey, Found, Kind, LeftOut, Own, Scan};
use claude_switch_core::housekeeping::size_text;
use claude_switch_core::sessions::{folder_key, folder_name};
use claude_switch_core::{Config, Refusal, Roots, Session};
use mdshared_app::job::Job;
use mdshared_ui::check::{TICK, Tick, draw_tick, draw_tick_state};
use mdshared_ui::controls::checkbox::State as TickState;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw, OK, Pending};
use crate::source::Source;
use crate::state::{AppState, PollJob, Target, poll_job};

pub const COMMAND: u32 = 251;
pub const LABEL: &str = "Clean up duplicates…";
/// A visible row's hit id is `ROW` plus its slot in `DuplicatesDialog::drawn_keys`.
const ROW: u32 = 1000;
const ROW_H: f32 = 46.0;

/// Identifies one listed row by its owning account and transcript path (never by list index).
pub type RowKey = FileKey;

/// Background workers and generation state for "Clean up duplicates…".
#[derive(Default)]
pub struct State {
    /// Incremented whenever a scan starts; results from earlier generations are dropped.
    generation: u64,
    /// A transcript scan running off the window's thread, tagged with its generation.
    scan: Option<DuplicateScan>,
    /// A hide batch running off the window's thread.
    deleting: Option<Job<HideReport>>,
    editing_hidden: Option<(HiddenAction, HiddenJob)>,
    removing_hidden: Option<RemoveHiddenJob>,
    hidden: Option<HiddenRows>,
}

impl State {
    /// True while a hidden duplicate operation is still running.
    pub fn changing(&self) -> bool {
        self.deleting.is_some() || self.editing_hidden.is_some() || self.removing_hidden.is_some()
    }

    /// Cancels any running transcript scan (the dialog closed or a new scan started).
    pub fn cancel_scan(&mut self) {
        if let Some((_, job)) = self.scan.take() {
            job.cancel();
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel_scan();
    }
}

/// One session that can go, keyed by account and transcript path.
struct Row {
    key: RowKey,
    id: String,
    title: String,
    folder: PathBuf,
    active_ms: u64,
    holder: String,
    found: Found,
    paths: Option<PhysicalPaths>,
    /// Why it cannot be hidden now (pinned, sleeping tab, running): shown, never ticked.
    block: Option<&'static str>,
}

/// The parts of the list, in their order.
const SECTIONS: [(&str, &str); 3] = [
    ("Duplicates", "everything in them is also in a longer session"),
    ("Almost the same", "kept: each has something of its own"),
    ("Handed over", "kept: the new session has a summary, not the messages"),
];

fn section(kind: Kind) -> usize {
    match kind {
        Kind::Copy => 0,
        Kind::Almost(_) => 1,
        Kind::HandedOver => 2,
    }
}

/// A line of the list: a part's heading, or a row by its index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Head(usize),
    Row(usize),
}

impl Row {
    /// How it relates to the other session, for its second line.
    fn relation(&self) -> String {
        let holder = &self.holder;
        match self.found.kind {
            Kind::Copy => format!("all in “{holder}”"),
            Kind::HandedOver => format!("handed over to “{holder}”"),
            Kind::Almost(Own::Messages(1)) => format!("1 message of its own, the rest in “{holder}”"),
            Kind::Almost(Own::Messages(n)) => format!("{n} messages of its own, the rest in “{holder}”"),
            Kind::Almost(Own::Records) => format!("notes of its own, all messages in “{holder}”"),
            Kind::Almost(Own::Files) => format!("files of its own, all messages in “{holder}”"),
            Kind::Almost(Own::TooLarge) => format!("all in “{holder}”, but too large to hide"),
        }
    }

    /// The whole reason it has no box, for the line under the list.
    fn why_kept(&self) -> Option<String> {
        let holder = &self.holder;
        let why = match self.found.kind {
            Kind::Copy => return self.block.map(block_text),
            Kind::HandedOver => {
                format!("Not a duplicate: “{holder}” began with a summary of it, so its own messages are nowhere else.")
            }
            Kind::Almost(Own::Messages(1)) => {
                format!("Not a duplicate: 1 of its messages (a prompt, an answer or a tool call) is not in “{holder}”.")
            }
            Kind::Almost(Own::Messages(n)) => {
                format!("Not a duplicate: {n} of its messages (prompts, answers and tool calls) are not in “{holder}”.")
            }
            Kind::Almost(Own::Records) => format!(
                "Every message is in “{holder}”, but something else is not: a prompt that was never sent, \
                 a hook's output, turns that were rewound there or another order."
            ),
            Kind::Almost(Own::Files) => format!(
                "Every message is in “{holder}”, but its folder has files (agents' chats or long tool output) \
                 that the other's folder lacks."
            ),
            Kind::Almost(Own::TooLarge) => {
                format!("Everything is in “{holder}”, but Switch hides no transcript over 64 MB.")
            }
        };
        Some(format!("{why} Show in list takes you to it, to open or delete it yourself."))
    }
}

/// Input for one ticked row sent to the background hide worker.
struct HideItem {
    id: String,
    key: RowKey,
    title: String,
    found: Found,
    paths: Option<PhysicalPaths>,
    moved_to: Option<String>,
    /// Already refused on the window thread before spawning (live tab, running, pinned, or list
    /// moved to another account's file).
    preflight_kept: Option<String>,
}

/// Result for one ticked row returned by the background hide worker.
enum HideOutcome {
    Moved { id: String, key: RowKey },
    Kept { title: String, why: String },
}

/// Batch result sent back from the background hide worker to the window thread.
struct HideReport {
    outcomes: Vec<HideOutcome>,
}

pub(crate) type HiddenRows = Result<Vec<hidden::Entry>, String>;
type DuplicateScan = (u64, Job<(Vec<Scanned>, LeftOut, HiddenRows)>);
type HiddenJob = Job<(Result<(), Refusal>, HiddenRows)>;
type RemoveHiddenJob = Job<(RemoveHiddenReport, HiddenRows)>;
const SHOW_HIDDEN: u32 = 3;
const FORGET: u32 = 4;
const REMOVE_HIDDEN: u32 = 5;
const SHOW_IN_LIST: u32 = 6;
const TICK_ALL: u32 = 7;

enum RemoveHiddenOutcome {
    Removed,
    Kept { name: String, why: String },
}

struct RemoveHiddenReport {
    outcomes: Vec<RemoveHiddenOutcome>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HiddenAction {
    Restore,
    Forget,
}

impl HiddenAction {
    fn error_title(self) -> &'static str {
        match self {
            Self::Restore => "Could not restore duplicate",
            Self::Forget => "Could not forget the record",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PhysicalPaths {
    copy: PathBuf,
    holder: PathBuf,
}

impl PhysicalPaths {
    /// Resolve only on a worker. An unreachable transcript has no verified path.
    fn resolve(found: &Found) -> Option<Self> {
        Some(Self { copy: found.key.file.canonicalize().ok()?, holder: found.holder_key.file.canonicalize().ok()? })
    }
}

#[derive(Clone)]
struct Scanned {
    found: Found,
    paths: Option<PhysicalPaths>,
}

impl Scanned {
    fn demo(found: Found) -> Self {
        let paths = Some(PhysicalPaths { copy: found.key.file.clone(), holder: found.holder_key.file.clone() });
        Self { found, paths }
    }
}

pub struct DuplicatesDialog {
    show_hidden: bool,
    hidden: Option<HiddenRows>,
    selected_hidden: Option<Record>,
    /// Ticked hidden records for explicit removal to the Recycle Bin. Always empty by default.
    ticked_hidden: HashSet<Record>,
    hidden_scroll: usize,
    /// Scan generation this dialog is waiting for; stale results with another id are dropped.
    generation: u64,
    /// `None` while the scan runs.
    rows: Option<Vec<Row>>,
    /// Ticked rows, keyed by `(account, path)`. Always empty when the list arrives.
    ticked: HashSet<RowKey>,
    /// Keyboard highlight, keyed by `(account, path)`.
    highlight: Option<RowKey>,
    /// Inline reason shown when Hide is stopped (e.g. a holder ticked with its copy).
    notice: Option<String>,
    scroll: usize,
    rows_in_view: usize,
    /// What the scan could not list.
    left_out: LeftOut,
    /// The exact `(account, path)` painted for each visible hit slot `ROW + slot`.
    drawn_keys: Vec<RowKey>,
}

/// The slug of the account whose `cli_dir` holds `file`, or empty when none matches.
pub(crate) fn account_of(config: &Config, file: &Path) -> String {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\");
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        s.trim_end_matches('\\').to_ascii_lowercase()
    };
    let f = norm(file);
    config
        .accounts
        .iter()
        .filter_map(|a| {
            let dir = norm(&a.cli_dir);
            let matched = !dir.is_empty() && f.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('\\'));
            matched.then_some((dir.len(), a.slug.as_str()))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, slug)| slug.to_owned())
        .unwrap_or_default()
}

/// Detect holder conflicts using the row keys and the paths resolved during the worker scan.
fn conflicting_holder_keys(rows: &[Row], ticked: &HashSet<RowKey>) -> Vec<(RowKey, String)> {
    let mut held_keys: HashSet<&RowKey> = HashSet::new();
    let mut held_paths: HashSet<&Path> = HashSet::new();
    for r in rows {
        if ticked.contains(&r.key) {
            held_keys.insert(&r.found.holder_key);
            if let Some(paths) = &r.paths {
                held_paths.insert(paths.holder.as_path());
            }
        }
    }
    rows.iter()
        .filter(|r| {
            ticked.contains(&r.key)
                && (held_keys.contains(&r.key)
                    || r.paths.as_ref().is_some_and(|paths| held_paths.contains(paths.copy.as_path())))
        })
        .map(|r| (r.key.clone(), r.title.clone()))
        .collect()
}

impl AppState {
    /// The stable `(account, path)` key for `session`.
    pub(crate) fn row_key(&self, session: &Session) -> RowKey {
        RowKey { account: account_of(&self.config, &session.file), file: session.file.clone() }
    }

    fn session_by_key(&self, key: &RowKey) -> Option<&Session> {
        self.sessions.iter().find(|s| self.row_key(s) == *key)
    }

    /// Lowercase session ids currently running anywhere: external pid records plus live tabs of
    /// this window (excluding sleeping tabs).
    pub(crate) fn live_running_ids(&self) -> HashSet<String> {
        let mut out: HashSet<String> = self.running_ids.iter().map(|id| id.to_ascii_lowercase()).collect();
        for t in &self.tabs.list {
            let live = t.term.running()
                || t.lost.is_some()
                || t.stream.as_ref().is_some_and(|st| !st.ended)
                || (self.source.is_demo() && t.term.ended.is_none() && t.memory.asleep().is_none());
            if !live {
                continue;
            }
            for id in [
                t.session.as_deref(),
                t.resume_id.as_deref(),
                t.last_verified.as_deref(),
                t.stream.as_ref().and_then(|st| st.session.session()),
            ]
            .into_iter()
            .flatten()
            {
                out.insert(id.to_ascii_lowercase());
            }
        }
        out
    }

    /// Why a duplicates row cannot be ticked: running/open/pinned, or report-only (`HandedOver`
    /// and `Almost`).
    fn row_block(&self, id: &str, kind: Kind, paths: Option<&PhysicalPaths>) -> Option<&'static str> {
        if let Some(block) = self.delete_block(id) {
            Some(block)
        } else if !kind.hideable() {
            Some("Report only")
        } else if !self.source.is_demo()
            && let Some(reason) = hidden::hide_unavailable()
        {
            Some(reason)
        } else if paths.is_none() {
            Some("Could not verify both transcript paths. Scan again.")
        } else {
            None
        }
    }

    /// Updates an open duplicates dialog when running state, tabs, or ambiguity change: drops
    /// sessions that are now running or open in a live tab, and refreshes disabled reasons
    /// (keeping sleeping tabs and report-only handovers listed but disabled).
    pub(crate) fn sync_duplicates_dialog(&mut self) {
        if !matches!(self.dialog, Some(Dialog::Duplicates(_))) {
            return;
        }
        let live = self.live_running_ids();
        let ambiguous = self.ambiguous_ids.clone();
        let blocks: Vec<(RowKey, Option<&'static str>)> = match &self.dialog {
            Some(Dialog::Duplicates(d)) => match &d.rows {
                Some(rows) => rows
                    .iter()
                    .map(|r| (r.key.clone(), self.row_block(&r.id, r.found.kind, r.paths.as_ref())))
                    .collect(),
                None => return,
            },
            _ => return,
        };
        let Some(Dialog::Duplicates(d)) = &mut self.dialog else { return };
        let Some(rows) = &mut d.rows else { return };
        rows.retain(|r| {
            let low = r.id.to_ascii_lowercase();
            !live.contains(&low) && !ambiguous.contains(&low)
        });
        for row in rows.iter_mut() {
            if let Some((_, block)) = blocks.iter().find(|(k, _)| k == &row.key) {
                row.block = *block;
            }
        }
        let tickable: HashSet<&RowKey> = rows.iter().filter(|r| r.block.is_none()).map(|r| &r.key).collect();
        d.ticked.retain(|k| tickable.contains(k));
        if let Some(hl) = &d.highlight
            && !rows.iter().any(|r| &r.key == hl)
        {
            d.highlight = None;
        }
    }

    /// Opens the dialog and starts the scan on a background [`Job`] (at once in the demo).
    pub fn ask_duplicates(&mut self) {
        if self.duplicates.changing() {
            self.toast("Duplicate cleanup is still running.".into(), Instant::now());
            return;
        }
        self.show_sessions();
        self.duplicates.cancel_scan();
        self.duplicates.generation = self.duplicates.generation.wrapping_add(1);
        let generation = self.duplicates.generation;
        self.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
            generation,
            rows: None,
            show_hidden: false,
            hidden: self.duplicates.hidden.clone(),
            selected_hidden: None,
            ticked_hidden: HashSet::new(),
            hidden_scroll: 0,
            ticked: HashSet::new(),
            highlight: None,
            notice: None,
            scroll: 0,
            rows_in_view: 8,
            left_out: LeftOut::default(),
            drawn_keys: Vec::new(),
        })));
        let Source::Real(roots) = &self.source else {
            self.apply_hidden_duplicates(Ok(Vec::new()));
            let found = demo_found(self).into_iter().map(Scanned::demo).collect();
            return self.duplicates_found(generation, found);
        };
        let roots = roots.clone();
        let entries: Vec<Entry> =
            self.sessions.iter().map(|s| Entry { id: s.id.clone(), key: self.row_key(s) }).collect();
        let running = self.live_running_ids();
        let known_ambiguous = self.ambiguous_ids.clone();
        let config = self.config.clone();
        let now = crate::list::now_ms();
        match Job::start(self.wake_fn(), move |cancel, _| {
            hidden::recover_removing(&roots, &config);
            let hidden = hidden::list(&roots, &config).map_err(|e| e.to_string());
            let (disk_ambiguous, partial) = claude_switch_core::sessions::ambiguous_transcript_ids(&config);
            if partial {
                // An account's projects folder could not be read: uniqueness across accounts cannot
                // be verified, so keep everything rather than risk a false match.
                return (Vec::new(), LeftOut { unread: entries.len(), ..LeftOut::default() }, hidden);
            }
            let entries: Vec<_> =
                entries.into_iter().filter(|entry| hidden::is_project_transcript(&config, &entry.key.file)).collect();
            let mut ambiguous = known_ambiguous;
            ambiguous.extend(disk_ambiguous);
            let Scan { found, left_out } =
                duplicates::scan_all(&entries, &running, &ambiguous, now, || cancel.cancelled()).unwrap_or_default();
            (
                found
                    .into_iter()
                    .take_while(|_| !cancel.cancelled())
                    .map(|found| Scanned { paths: PhysicalPaths::resolve(&found), found })
                    .collect(),
                left_out,
                hidden,
            )
        }) {
            Ok(job) => self.duplicates.scan = Some((generation, job)),
            Err(e) => {
                self.dialog = None;
                self.error("Could not scan for duplicates", e.to_string());
            }
        }
    }

    /// Applies a scan result only when it belongs to the currently open dialog's generation.
    fn duplicates_found(&mut self, generation: u64, found: Vec<Scanned>) {
        let Some(Dialog::Duplicates(d)) = &self.dialog else { return };
        if d.generation != generation || d.rows.is_some() {
            return;
        }
        let live = self.live_running_ids();
        let mut rows: Vec<Row> = found
            .into_iter()
            .filter_map(|Scanned { found: f, paths }| {
                let low = f.id.to_ascii_lowercase();
                if live.contains(&low) || self.ambiguous_ids.contains(&low) {
                    return None;
                }
                // Match by exact (account, path) key so a refresh cannot rebind a row to another
                // account's file that shares the same session id.
                let s = self.session_by_key(&f.key).filter(|s| s.id == f.id)?;
                let holder = self.session_by_key(&f.holder_key).filter(|h| h.id == f.holder)?;
                let block = self.row_block(&s.id, f.kind, paths.as_ref());
                Some(Row {
                    key: f.key.clone(),
                    id: s.id.clone(),
                    title: self.title_of(s).to_owned(),
                    folder: s.cwd.clone(),
                    active_ms: s.last_active_ms,
                    holder: self.title_of(holder).to_owned(),
                    found: f,
                    paths,
                    block,
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            (section(a.found.kind), std::cmp::Reverse(a.active_ms), &a.key.account, &a.key.file).cmp(&(
                section(b.found.kind),
                std::cmp::Reverse(b.active_ms),
                &b.key.account,
                &b.key.file,
            ))
        });
        if let Some(Dialog::Duplicates(d)) = &mut self.dialog
            && d.generation == generation
        {
            d.rows = Some(rows);
            // No row is ticked by default: the user explicitly chooses what to hide.
            d.ticked.clear();
            d.notice = None;
        }
    }

    /// Starts hiding the ticked sessions on a background worker thread.
    fn start_delete_duplicates(&mut self, now: Instant, rows: Vec<Row>) {
        if self.source.is_demo() {
            return self.toast(format!("Demo: {} session(s) were not hidden", rows.len()), now);
        }
        if self.duplicates.changing() {
            return self.toast("Duplicate cleanup is still running.".into(), now);
        }
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let live = self.live_running_ids();
        let count = rows.len();
        let items: Vec<HideItem> = rows
            .into_iter()
            .map(|row| {
                let low = row.id.to_ascii_lowercase();
                let swapped = self.by_id.get(&row.id).is_some_and(|&i| self.row_key(&self.sessions[i]) != row.key);
                let preflight_kept = if !row.found.kind.hideable() {
                    Some(duplicates::Kept::ReportOnly.text().into())
                } else if live.contains(&low) {
                    Some("It is open in a running tab or process. Close it first.".into())
                } else if self.ambiguous_ids.contains(&low) {
                    Some("another account holds a transcript with the same session id. Kept.".into())
                } else if swapped {
                    Some("the list refreshed and this session now points to another account's file. Scan again.".into())
                } else if self.session_by_key(&row.key).is_none() {
                    Some("it is no longer in the list. Scan again.".into())
                } else {
                    self.delete_block(&row.id).map(block_text)
                };
                let moved_to = self.marks.handed_over_to(&row.id).filter(|to| self.marks.pinned(to)).map(str::to_owned);
                HideItem {
                    id: row.id,
                    key: row.key,
                    title: row.title,
                    found: row.found,
                    paths: row.paths,
                    moved_to,
                    preflight_kept,
                }
            })
            .collect();
        let config = self.config.clone();
        match Job::start(self.wake_fn(), move |_, _| run_hide_batch(roots, config, items)) {
            Ok(job) => {
                self.duplicates.deleting = Some(job);
                self.toast(format!("Hiding {count} session(s)\u{2026}"), now);
            }
            Err(e) => self.error("Could not hide duplicates", e.to_string()),
        }
    }

    /// Collects completed duplicate scan and hide background jobs. True when state changed.
    pub fn take_duplicates_jobs(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some((generation, job)) = &self.duplicates.scan
            && let outcome = poll_job(job)
            && !matches!(outcome, PollJob::Pending)
        {
            let generation = *generation;
            self.duplicates.scan = None;
            if let PollJob::Done((found, left_out, hidden)) = outcome {
                self.apply_hidden_duplicates(hidden);
                self.duplicates_found(generation, found);
                if let Some(Dialog::Duplicates(d)) = &mut self.dialog
                    && d.generation == generation
                {
                    d.left_out = left_out;
                }
            } else {
                self.duplicates_found(generation, Vec::new());
            }
            changed = true;
        }
        if let Some(job) = &self.duplicates.deleting
            && let outcome = poll_job(job)
            && !matches!(outcome, PollJob::Pending)
        {
            self.duplicates.deleting = None;
            if let PollJob::Done(report) = outcome {
                self.finish_delete_duplicates(now, report);
            } else {
                self.error("Duplicates not hidden", "The duplicate hide worker stopped unexpectedly.".into());
            }
            changed = true;
        }
        if let Some((action, job)) = &self.duplicates.editing_hidden
            && let outcome = poll_job(job)
            && !matches!(outcome, PollJob::Pending)
        {
            let action = *action;
            self.duplicates.editing_hidden = None;
            if let PollJob::Done((result, entries)) = outcome {
                self.apply_hidden_duplicates(entries);
                if action == HiddenAction::Restore {
                    self.refresh(now);
                }
                match result {
                    Ok(()) => self.toast(
                        match action {
                            HiddenAction::Restore => "Duplicate restored",
                            HiddenAction::Forget => "Hidden duplicate record forgotten",
                        }
                        .into(),
                        now,
                    ),
                    Err(e) => self.warn(action.error_title(), e.to_string()),
                }
            } else {
                self.warn(action.error_title(), "The worker stopped. Refresh the hidden duplicates list.".into());
            }
            changed = true;
        }
        if let Some(job) = &self.duplicates.removing_hidden
            && let outcome = poll_job(job)
            && !matches!(outcome, PollJob::Pending)
        {
            self.duplicates.removing_hidden = None;
            if let PollJob::Done((report, entries)) = outcome {
                self.finish_remove_hidden(now, report, entries);
            } else {
                self.warn(
                    "Could not remove hidden duplicates",
                    "The removal worker stopped. Refresh the hidden duplicates list.".into(),
                );
            }
            changed = true;
        }
        changed
    }

    pub(crate) fn apply_hidden_duplicates(&mut self, entries: HiddenRows) {
        self.duplicates.hidden = Some(entries.clone());
        if let Some(Dialog::Duplicates(dialog)) = &mut self.dialog {
            if let Ok(rows) = &entries {
                let removable: HashSet<&Record> = rows
                    .iter()
                    .filter(|r| r.blocked.is_none() && r.remove_blocked.is_none())
                    .map(|r| &r.record)
                    .collect();
                dialog.ticked_hidden.retain(|r| removable.contains(r));
            } else {
                dialog.ticked_hidden.clear();
            }
            dialog.hidden = Some(entries);
        }
    }

    /// Moves the user-selected hidden duplicate records to the Recycle Bin on a background worker.
    pub(crate) fn start_remove_hidden(&mut self, now: Instant, records: Vec<Record>) {
        if records.is_empty() {
            return;
        }
        if self.source.is_demo() {
            return self.toast(format!("Demo: {} hidden duplicate(s) were not removed", records.len()), now);
        }
        if self.duplicates.changing() {
            return self.toast("Duplicate cleanup is still running.".into(), now);
        }
        let Source::Real(roots) = &self.source else { return };
        let (roots, config, bin) = (roots.clone(), self.config.clone(), Arc::clone(&self.recycle));
        let count = records.len();
        match Job::start(self.wake_fn(), move |_, _| {
            let report = run_remove_hidden_batch(&roots, &config, bin.as_ref(), records);
            hidden::recover_removing(&roots, &config);
            let entries = hidden::list(&roots, &config).map_err(|e| e.to_string());
            (report, entries)
        }) {
            Ok(job) => {
                self.duplicates.removing_hidden = Some(job);
                self.toast(format!("Moving {count} hidden duplicate(s) to the Recycle Bin\u{2026}"), now);
            }
            Err(e) => self.error("Could not remove hidden duplicates", e.to_string()),
        }
    }

    fn finish_remove_hidden(&mut self, now: Instant, report: RemoveHiddenReport, entries: HiddenRows) {
        self.apply_hidden_duplicates(entries);
        let mut removed = 0usize;
        let mut problems = Vec::new();
        for outcome in report.outcomes {
            match outcome {
                RemoveHiddenOutcome::Removed => removed += 1,
                RemoveHiddenOutcome::Kept { name, why } => {
                    problems.push(format!("\u{201c}{name}\u{201d} was kept: {why}"))
                }
            }
        }
        if removed > 0 {
            self.refresh(now);
        }
        let lead = format!("Moved {removed} hidden duplicate(s) to the Recycle Bin");
        if problems.is_empty() {
            self.toast(lead, now);
        } else {
            self.warn("Hidden duplicate removal needs attention", format!("{lead}.\n\n{}", problems.join("\n")));
        }
    }

    fn edit_hidden_duplicate(&mut self, record: Record, action: HiddenAction) {
        let Source::Real(roots) = &self.source else { return };
        if self.duplicates.changing() {
            return;
        }
        let (roots, config) = (roots.clone(), self.config.clone());
        match Job::start(self.wake_fn(), move |_, _| {
            let result = match action {
                HiddenAction::Restore => hidden::restore(&roots, &config, &record),
                HiddenAction::Forget => hidden::forget(&roots, &config, &record),
            };
            (result, hidden::list(&roots, &config).map_err(|e| e.to_string()))
        }) {
            Ok(job) => self.duplicates.editing_hidden = Some((action, job)),
            Err(e) => self.error(action.error_title(), e.to_string()),
        }
    }

    /// Hiding preserves marks and summaries so the restored session keeps its metadata.
    fn finish_delete_duplicates(&mut self, now: Instant, report: HideReport) {
        let mut hidden_ids = Vec::new();
        let mut problems = Vec::new();
        for outcome in report.outcomes {
            match outcome {
                HideOutcome::Kept { title, why } => problems.push(format!("“{title}” was kept: {why}")),
                HideOutcome::Moved { id, key } => {
                    let config = &self.config;
                    self.sessions
                        .retain(|s| RowKey { account: account_of(config, &s.file), file: s.file.clone() } != key);
                    hidden_ids.push(id);
                }
            }
        }
        let lead = format!("Hidden {} session(s)", hidden_ids.len());
        if hidden_ids.is_empty() {
            self.refresh(now);
        } else {
            self.duplicates_finish_dropped(&hidden_ids, now);
        }
        if problems.is_empty() {
            self.toast(lead, now);
        } else {
            self.warn("Duplicate cleanup needs attention", format!("{lead}.\n\n{}", problems.join("\n")));
        }
    }

    /// Rebuilds the list indexes after duplicates cleanup drops moved sessions, then refreshes.
    fn duplicates_finish_dropped(&mut self, removed_ids: &[String], now: Instant) {
        self.by_id = self.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
        for id in removed_ids {
            if !self.by_id.contains_key(id) {
                self.archive_picks.remove(id);
                if self.selected.as_deref() == Some(id.as_str()) {
                    self.selected = None;
                    self.details_reader = None;
                }
            }
        }
        self.rebuild_threads();
        self.rebuild_view();
        if self.selected.is_none() {
            self.select_first();
        }
        self.refresh(now);
    }
}

/// Same unsaved-pin wording as `delete.rs`, kept private to duplicates cleanup.
const PIN_NOT_SAVED: &str = "its pin moved to the new session, but marks.json could not be saved yet (another window was writing it), so as saved it is still pinned. Retry Hide once Switch has saved the pin.";

fn saved_pin_check(roots: &Roots, id: &str, moved_to: Option<&str>) -> Result<(), String> {
    let saved = claude_switch_core::marks::Marks::load(roots).map_err(|e| e.to_string())?;
    if !saved.pinned(id) {
        return Ok(());
    }
    match moved_to {
        Some(to) if !saved.pinned(to) => Err(PIN_NOT_SAVED.into()),
        _ => Err(block_text("Pinned")),
    }
}

fn block_text(block: &str) -> String {
    match block {
        "Running" => "It is running. Close it first.".into(),
        "Open in a tab" => "It is open in a tab. Close the tab first.".into(),
        "Pinned" => "It is pinned. Unpin it first.".into(),
        other => other.into(),
    }
}

/// Re-checks pins and cross-account identity before hiding each selected copy.
fn run_hide_batch(roots: Roots, config: Config, items: Vec<HideItem>) -> HideReport {
    let mut held_keys: HashSet<RowKey> = HashSet::new();
    let mut held_paths: HashSet<PathBuf> = HashSet::new();
    for item in &items {
        if item.preflight_kept.is_none() && item.found.kind.hideable() {
            held_keys.insert(item.found.holder_key.clone());
            if let Some(paths) = &item.paths {
                held_paths.insert(paths.holder.clone());
            }
            if let Ok(holder) = item.found.holder_key.file.canonicalize() {
                held_paths.insert(holder);
            }
        }
    }
    let mut outcomes = Vec::with_capacity(items.len());
    for item in items {
        if let Some(why) = item.preflight_kept {
            outcomes.push(HideOutcome::Kept { title: item.title, why });
            continue;
        }
        if !item.found.kind.hideable() {
            outcomes.push(HideOutcome::Kept { title: item.title, why: duplicates::Kept::ReportOnly.text().into() });
            continue;
        }
        let also = || {
            saved_pin_check(&roots, &item.id, item.moved_to.as_deref())?;
            let (ambiguous, partial) = claude_switch_core::sessions::ambiguous_transcript_ids(&config);
            if partial {
                return Err("could not verify all accounts' project folders. Nothing was hidden.".into());
            }
            if ambiguous.contains(&item.id.to_ascii_lowercase()) {
                return Err("another account holds a transcript with the same session id. Kept.".into());
            }
            let paths = PhysicalPaths::resolve(&item.found)
                .filter(|paths| Some(paths) == item.paths.as_ref())
                .ok_or("a transcript path changed or could not be verified. Scan again.")?;
            if held_keys.contains(&item.key) || held_paths.contains(&paths.copy) {
                return Err(
                    "it is the holder for a session in this batch. Hide the copy first, then scan again.".into()
                );
            }
            Ok(())
        };
        match hidden::hide(&roots, &config, &item.found, crate::list::now_ms(), also) {
            Ok(_) => outcomes.push(HideOutcome::Moved { id: item.id, key: item.key }),
            Err(e) => outcomes.push(HideOutcome::Kept { title: item.title, why: e.to_string() }),
        }
    }
    HideReport { outcomes }
}

fn run_remove_hidden_batch(roots: &Roots, config: &Config, bin: &dyn Bin, records: Vec<Record>) -> RemoveHiddenReport {
    let mut outcomes = Vec::with_capacity(records.len());
    for record in records {
        let name = record.original.clone();
        match hidden::remove(roots, config, &record, bin) {
            Ok(()) => outcomes.push(RemoveHiddenOutcome::Removed),
            Err(e) => outcomes.push(RemoveHiddenOutcome::Kept { name, why: e.to_string() }),
        }
    }
    RemoveHiddenReport { outcomes }
}

/// The demo's findings: in each of the first folders with three sessions or more, its oldest
/// is a copy of its newest, and the one before an original handed over to it.
fn demo_found(st: &AppState) -> Vec<Found> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for s in &st.sessions {
        let key = folder_key(&s.cwd);
        if key.is_empty() || !seen.insert(key.clone()) {
            continue;
        }
        let mut same: Vec<_> = st.sessions.iter().filter(|o| folder_key(&o.cwd) == key).collect();
        if same.len() < 3 {
            continue;
        }
        same.sort_by_key(|o| std::cmp::Reverse(o.last_active_ms));
        let (newest, oldest, before) = (same[0], same[same.len() - 1], same[same.len() - 2]);
        let holder_key = st.row_key(newest);
        out.push(Found {
            id: oldest.id.clone(),
            key: st.row_key(oldest),
            holder: newest.id.clone(),
            holder_key: holder_key.clone(),
            kind: Kind::Copy,
            digest: duplicates::Digest::default(),
            holder_digest: duplicates::Digest::default(),
        });
        out.push(Found {
            id: before.id.clone(),
            key: st.row_key(before),
            holder: newest.id.clone(),
            holder_key,
            kind: Kind::HandedOver,
            digest: duplicates::Digest::default(),
            holder_digest: duplicates::Digest::default(),
        });
        if same.len() > 3 {
            let almost = same[1];
            out.push(Found {
                id: almost.id.clone(),
                key: st.row_key(almost),
                holder: newest.id.clone(),
                holder_key: st.row_key(newest),
                kind: Kind::Almost(Own::Messages(4)),
                digest: duplicates::Digest::default(),
                holder_digest: duplicates::Digest::default(),
            });
        }
        if out.len() >= 6 {
            break;
        }
    }
    out
}

impl DuplicatesDialog {
    fn hidden_entries(&self) -> &[hidden::Entry] {
        self.hidden.as_ref().and_then(|rows| rows.as_ref().ok()).map_or(&[], Vec::as_slice)
    }

    fn selected_hidden(&self) -> Option<&hidden::Entry> {
        let selected = self.selected_hidden.as_ref()?;
        self.hidden_entries().iter().find(|row| row.record == *selected)
    }

    fn can_remove_hidden(row: &hidden::Entry) -> bool {
        row.blocked.is_none() && row.remove_blocked.is_none()
    }

    fn ticked_hidden_count(&self) -> usize {
        self.hidden_entries()
            .iter()
            .filter(|r| Self::can_remove_hidden(r) && self.ticked_hidden.contains(&r.record))
            .count()
    }

    fn picked_hidden_records(&self) -> Vec<Record> {
        self.hidden_entries()
            .iter()
            .filter(|r| Self::can_remove_hidden(r) && self.ticked_hidden.contains(&r.record))
            .map(|r| r.record.clone())
            .collect()
    }

    fn toggle_hidden(&mut self, record: &Record) {
        let allowed = self.hidden_entries().iter().any(|r| &r.record == record && Self::can_remove_hidden(r));
        if allowed && !self.ticked_hidden.remove(record) {
            self.ticked_hidden.insert(record.clone());
        }
    }

    fn ticked_count(&self) -> usize {
        self.rows.as_ref().map_or(0, |rows| rows.iter().filter(|r| self.ticked.contains(&r.key)).count())
    }

    fn take_ticked_rows(&mut self) -> Vec<Row> {
        let Some(rows) = self.rows.take() else { return Vec::new() };
        let (picked, rest): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| self.ticked.contains(&r.key));
        if picked.is_empty() {
            self.rows = Some(rest);
        }
        picked
    }

    /// Ticks or unticks a row; one without a box says why instead.
    fn toggle_key(&mut self, key: &RowKey) {
        let row = self.rows.iter().flatten().find(|r| &r.key == key);
        let allowed = row.is_some_and(|r| r.block.is_none());
        self.notice = row.filter(|r| r.block.is_some()).and_then(Row::why_kept);
        if allowed && !self.ticked.remove(key) {
            self.ticked.insert(key.clone());
        }
        self.highlight = Some(key.clone());
    }

    /// Every row that can be hidden, ticked or not.
    fn tickable(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().flatten().filter(|r| r.block.is_none())
    }

    fn tick_state(&self) -> Option<TickState> {
        let all = self.tickable().count();
        (all > 0).then_some(match self.ticked_count() {
            0 => TickState::Unchecked,
            n if n == all => TickState::Checked,
            _ => TickState::Mixed,
        })
    }

    /// Ticks every row that can be hidden, or none when all were ticked.
    fn tick_all(&mut self) {
        self.ticked = match self.tick_state() {
            None | Some(TickState::Checked) => HashSet::new(),
            _ => self.tickable().map(|r| r.key.clone()).collect(),
        };
        self.notice = None;
    }

    /// The rows under the headings of the parts that have any.
    fn lines(&self) -> Vec<Line> {
        let mut out = Vec::new();
        let mut part = None;
        for (at, row) in self.rows.iter().flatten().enumerate() {
            let own = section(row.found.kind);
            if part != Some(own) {
                out.push(Line::Head(own));
                part = Some(own);
            }
            out.push(Line::Row(at));
        }
        out
    }

    fn left_out_text(&self) -> String {
        let LeftOut { busy, unread } = self.left_out;
        let mut out = String::new();
        if busy > 0 {
            out.push_str(&format!(" {busy} more run or changed in the last 15 minutes."));
        }
        if unread > 0 {
            out.push_str(&format!(" {unread} could not be read or hold records Switch does not know."));
        }
        out
    }

    pub(crate) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let pal = d.pal;
        let fixed = 162.0 + DIALOG_FOOTER;
        let rows = (((h - 48.0 - fixed) / ROW_H).floor() as usize).clamp(3, 9);
        self.rows_in_view = rows;
        let card = dialog_card(680.0, fixed + rows as f32 * ROW_H, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Clean up duplicates");
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;
        if self.show_hidden {
            let list = Rect::new(x, card.y + 82.0, width, rows as f32 * ROW_H);
            self.hidden_scroll = self.hidden_scroll.min(self.hidden_entries().len().saturating_sub(rows));
            let ticked_hidden = self.ticked_hidden_count();
            let heading = match &self.hidden {
                None => "Checking hidden duplicates\u{2026}".to_owned(),
                Some(Err(_)) => "Could not read hidden duplicates".to_owned(),
                Some(Ok(rows)) if rows.is_empty() => "No hidden duplicates.".to_owned(),
                Some(Ok(rows)) => format!("{} hidden \u{b7} {ticked_hidden} selected", rows.len()),
            };
            p.text(Face::Semibold, 13.0, x, card.y + 66.0, &heading, pal.text, width);
            p.frame(list, 5.0, pal.field, pal.line);
            let clip = p.clip(list);
            for (slot, row) in self.hidden_entries().iter().skip(self.hidden_scroll).take(rows).enumerate() {
                let r = Rect::new(x, list.y + slot as f32 * ROW_H, width, ROW_H);
                let id = ROW + slot as u32;
                let selected_row = self.selected_hidden.as_ref() == Some(&row.record);
                let removable = Self::can_remove_hidden(row);
                let is_ticked = removable && self.ticked_hidden.contains(&row.record);
                let lit = selected_row || d.hover == Some(Target::Dialog(id));
                if lit {
                    p.rbox(r.inset(2.0), 4.0, pal.selection);
                }
                let tick = if removable { Tick::new(is_ticked) } else { Tick::disabled(false) };
                let tick = if selected_row { tick.with_focus() } else { tick };
                draw_tick(p, &pal, Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
                let tx = r.x + 20.0 + TICK;
                let tw = r.w - TICK - 32.0;
                p.text(Face::Semibold, 13.0, tx, r.y + 17.0, &row.record.original, pal.text, tw);
                let path = row.record.project.display().to_string();
                let detail = row.blocked.as_deref().or(row.remove_blocked.as_deref()).unwrap_or(&path);
                let ink = if lit { pal.text } else { pal.muted };
                p.text(Face::Ui, 12.0, tx, r.y + 35.0, detail, ink, tw);
                d.hits.push((r, Target::Dialog(id)));
            }
            p.restore(clip);
            let selected = self.selected_hidden();
            let detail = selected
                .and_then(|r| r.blocked.as_deref().or(r.remove_blocked.as_deref()))
                .or_else(|| self.hidden.as_ref().and_then(|rows| rows.as_ref().err()).map(String::as_str));
            let (note, ink) = match detail {
                Some(detail) => (detail, pal.warn),
                None => (
                    "Tick hidden duplicates to move them to the Recycle Bin, or select a row to restore it. Nothing is deleted permanently.",
                    pal.muted,
                ),
            };
            p.paragraph(Face::Ui, 12.0, x, list.bottom() + 10.0, width, note, ink);
            let mut disabled = Vec::new();
            if ticked_hidden == 0 {
                disabled.push(REMOVE_HIDDEN);
            }
            if !selected.is_some_and(|r| r.blocked.is_none()) {
                disabled.push(OK);
            }
            let action = if selected.is_some_and(|r| r.can_forget) {
                ("Forget this record", false, FORGET)
            } else {
                ("Restore", false, OK)
            };
            d.footer_disabled(
                p,
                footer,
                &[
                    ("Remove\u{2026}", false, REMOVE_HIDDEN),
                    action,
                    ("Found duplicates", false, SHOW_HIDDEN),
                    ("Close", true, CANCEL),
                ],
                &disabled,
            );
            return;
        }
        let ticked = self.ticked_count();
        let head = match &self.rows {
            None => "Scanning the transcripts\u{2026}".to_owned(),
            Some(r) if r.is_empty() => "No duplicates found.".to_owned(),
            Some(r) => {
                let count = |part: usize| r.iter().filter(|r| section(r.found.kind) == part).count();
                let mut head = match count(0) {
                    0 => "No duplicates".to_owned(),
                    1 => "1 duplicate".to_owned(),
                    n => format!("{n} duplicates"),
                };
                if ticked > 0 {
                    let bytes = r.iter().filter(|r| self.ticked.contains(&r.key)).map(|r| r.found.digest.bytes).sum();
                    head.push_str(&format!(" \u{b7} {ticked} ticked, {}", size_text(bytes)));
                }
                for (part, what) in [(1, "almost the same"), (2, "handed over")] {
                    if count(part) > 0 {
                        head.push_str(&format!(" \u{b7} {} {what}", count(part)));
                    }
                }
                head
            }
        };
        p.text(Face::Semibold, 13.0, x, card.y + 66.0, &head, pal.text, width);
        let list = Rect::new(x, card.y + 82.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let now = crate::list::now_ms();
        let lines = self.lines();
        self.scroll = self.scroll.min(lines.len().saturating_sub(rows));
        self.drawn_keys.clear();
        let all_state = self.tick_state();
        for (slot, line) in lines.iter().skip(self.scroll).take(rows).enumerate() {
            let r = Rect::new(list.x, list.y + slot as f32 * ROW_H, list.w, ROW_H);
            let tick_box = Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK);
            let tx = r.x + 20.0 + TICK;
            let tw = r.w - TICK - 32.0;
            let row = match *line {
                Line::Head(part) => {
                    p.fill(r, pal.pane);
                    if let Some(state) = all_state.filter(|_| part == 0) {
                        if d.hover == Some(Target::Dialog(TICK_ALL)) {
                            p.rbox(r.inset(2.0), 4.0, pal.hover);
                        }
                        draw_tick_state(p, &pal, tick_box, state, Tick::new(false));
                        d.hits.push((r, Target::Dialog(TICK_ALL)));
                    }
                    let (title, about) = SECTIONS[part];
                    p.text(Face::Semibold, 13.0, tx, r.y + 16.0, title, pal.text, tw);
                    p.text(Face::Ui, 12.0, tx, r.y + 33.0, about, pal.muted, tw);
                    p.fill(Rect::new(r.x, r.bottom() - p.px(), r.w, p.px()), pal.line);
                    continue;
                }
                Line::Row(at) => match self.rows.as_ref().and_then(|rows| rows.get(at)) {
                    Some(row) => row,
                    None => continue,
                },
            };
            let hit = Target::Dialog(ROW + self.drawn_keys.len() as u32);
            let highlighted = self.highlight.as_ref() == Some(&row.key);
            if highlighted || d.hover == Some(hit) {
                p.rbox(r.inset(2.0), 4.0, if highlighted { pal.selection } else { pal.hover });
            }
            // A row that is only reported has no box, so none looks broken.
            if row.found.kind.hideable() {
                let on = self.ticked.contains(&row.key);
                let tick = if row.block.is_some() { Tick::disabled(on) } else { Tick::new(on) };
                draw_tick(p, &pal, tick_box, if highlighted { tick.with_focus() } else { tick });
            }
            p.text(Face::Semibold, 13.0, tx, r.y + 17.0, &row.title, pal.text, tw);
            let folder = folder_name(&row.folder);
            let mut line =
                format!("{}  \u{b7}  {folder}  \u{b7}  {}", row.relation(), crate::list::ago(now, row.active_ms));
            if let Some(block) = row.block.filter(|_| row.found.kind.hideable()) {
                line = format!("{block}  \u{b7}  {line}");
            }
            let ink = if highlighted { pal.text } else { pal.muted };
            p.text(Face::Ui, 12.0, tx, r.y + 35.0, &line, ink, tw);
            self.drawn_keys.push(row.key.clone());
            d.hits.push((r, hit));
        }
        p.restore(clip);
        if let Some((track, thumb)) =
            mdshared_ui::scroll::scrollbar(list, lines.len() as f32 * ROW_H, list.h, self.scroll as f32 * ROW_H)
        {
            mdshared_ui::scroll::draw_scrollbar(p, &pal, track, thumb, false);
        }
        let (note, ink) = match &self.notice {
            Some(msg) => (msg.clone(), pal.warn),
            None => (
                format!(
                    "Hide puts a ticked duplicate out of the list; Hidden duplicates brings it back. \
                     Rows without a box are only reported; click one to see why.{}",
                    self.left_out_text()
                ),
                pal.muted,
            ),
        };
        p.paragraph(Face::Ui, 12.0, x, list.bottom() + 10.0, width, &note, ink);
        let mut disabled = Vec::new();
        if ticked == 0 {
            disabled.push(OK);
        }
        if self.highlight.is_none() {
            disabled.push(SHOW_IN_LIST);
        }
        d.footer_disabled(
            p,
            footer,
            &[
                ("Hide", false, OK),
                ("Show in list", false, SHOW_IN_LIST),
                ("Hidden duplicates", false, SHOW_HIDDEN),
                ("Close", true, CANCEL),
            ],
            &disabled,
        );
    }

    /// Handles clicks in either the found or hidden duplicates list.
    pub(crate) fn click(mut self: Box<Self>, st: &mut AppState, now: Instant, id: u32) {
        match id {
            CANCEL => st.duplicates.cancel_scan(),
            SHOW_HIDDEN => {
                self.show_hidden = !self.show_hidden;
                st.dialog = Some(Dialog::Duplicates(self));
            }
            OK if self.show_hidden => {
                if let Some(row) = self.selected_hidden().filter(|r| r.blocked.is_none()) {
                    st.edit_hidden_duplicate(row.record.clone(), HiddenAction::Restore);
                }
                st.dialog = Some(Dialog::Duplicates(self));
            }
            SHOW_IN_LIST if !self.show_hidden => {
                let row = self.rows.iter().flatten().find(|r| self.highlight.as_ref() == Some(&r.key));
                match row.map(|r| r.id.clone()) {
                    Some(id) => {
                        st.duplicates.cancel_scan();
                        st.select(&id);
                    }
                    None => st.dialog = Some(Dialog::Duplicates(self)),
                }
            }
            TICK_ALL if !self.show_hidden => {
                self.tick_all();
                st.dialog = Some(Dialog::Duplicates(self));
            }
            FORGET if self.show_hidden => {
                if let Some(row) = self.selected_hidden().filter(|r| r.can_forget) {
                    st.edit_hidden_duplicate(row.record.clone(), HiddenAction::Forget);
                }
                st.dialog = Some(Dialog::Duplicates(self));
            }
            REMOVE_HIDDEN if self.show_hidden => {
                let picked = self.picked_hidden_records();
                if picked.is_empty() {
                    st.dialog = Some(Dialog::Duplicates(self));
                } else {
                    let count = picked.len();
                    let title = if count == 1 { "Remove hidden duplicate?" } else { "Remove hidden duplicates?" };
                    let mut text = if count == 1 {
                        format!(
                            "Move the hidden duplicate \u{201c}{}\u{201d} to the Recycle Bin?\n\n\
                             Switch verifies its exact file identity and contents before moving it. \
                             You can restore it from the Recycle Bin; nothing is deleted permanently.",
                            picked[0].original
                        )
                    } else {
                        let shown: Vec<&str> = picked.iter().take(5).map(|r| r.original.as_str()).collect();
                        let more = count.saturating_sub(shown.len());
                        let list =
                            if more > 0 { format!("{}, and {more} more", shown.join(", ")) } else { shown.join(", ") };
                        format!(
                            "Move {count} selected hidden duplicates ({list}) to the Recycle Bin?\n\n\
                             Switch verifies each file's exact identity and contents before moving it. \
                             You can restore them from the Recycle Bin; nothing is deleted permanently."
                        )
                    };
                    if st.source.is_demo() {
                        text.push_str("\n\nDemo: nothing is removed.");
                    }
                    st.confirm_scroll = 0.0;
                    st.dialog = Some(Dialog::Confirm {
                        title: title.into(),
                        text,
                        ok: "Move to Recycle Bin".into(),
                        then: Pending::RemoveHidden { records: picked },
                    });
                }
            }
            OK => {
                if let Some(rows) = &self.rows {
                    let conflicts = conflicting_holder_keys(rows, &self.ticked);
                    if !conflicts.is_empty() {
                        let mut names = Vec::with_capacity(conflicts.len());
                        for (key, title) in conflicts {
                            self.ticked.remove(&key);
                            names.push(format!("\u{201c}{title}\u{201d}"));
                        }
                        self.notice = Some(format!(
                            "Unticked {} because it holds another ticked session in this batch. \
                             Review what is ticked and press Hide again.",
                            names.join(", ")
                        ));
                        st.dialog = Some(Dialog::Duplicates(self));
                        return;
                    }
                }
                let picked = self.take_ticked_rows();
                if picked.is_empty() {
                    st.dialog = Some(Dialog::Duplicates(self));
                } else {
                    st.duplicates.cancel_scan();
                    st.start_delete_duplicates(now, picked);
                }
            }
            id if id >= ROW => {
                let slot = (id - ROW) as usize;
                if self.show_hidden {
                    if let Some(record) = self.hidden_entries().get(self.hidden_scroll + slot).map(|r| r.record.clone())
                    {
                        self.selected_hidden = Some(record.clone());
                        self.toggle_hidden(&record);
                    }
                } else if let Some(key) = self.drawn_keys.get(slot).cloned() {
                    self.toggle_key(&key);
                }
                st.dialog = Some(Dialog::Duplicates(self));
            }
            _ => st.dialog = Some(Dialog::Duplicates(self)),
        }
    }

    /// Up and Down move the highlight, Space ticks it, Ctrl+A ticks all. True when the key was used.
    pub(crate) fn key(&mut self, key: &KeyName, mods: Mods) -> bool {
        if self.show_hidden {
            if matches!(key, KeyName::Space) {
                if let Some(selected) = self.selected_hidden.clone() {
                    self.toggle_hidden(&selected);
                }
                return true;
            }
            let rows = self.hidden_entries();
            if rows.is_empty() || !matches!(key, KeyName::Up | KeyName::Down) {
                return false;
            }
            let index =
                self.selected_hidden.as_ref().and_then(|selected| rows.iter().position(|r| &r.record == selected));
            let at = match (key, index) {
                (KeyName::Up, Some(index)) => index.saturating_sub(1),
                (_, Some(index)) => (index + 1).min(rows.len() - 1),
                _ => self.hidden_scroll.min(rows.len() - 1),
            };
            self.selected_hidden = Some(rows[at].record.clone());
            self.hidden_scroll = self.hidden_scroll.min(at).max(at.saturating_add(1).saturating_sub(self.rows_in_view));
            return true;
        }
        let n = self.rows.as_ref().map_or(0, Vec::len);
        match key {
            KeyName::Char(c) if mods.ctrl && c.eq_ignore_ascii_case(&'a') => self.tick_all(),
            KeyName::Space => {
                if let Some(k) = self.highlight.clone() {
                    self.toggle_key(&k);
                }
            }
            KeyName::Up | KeyName::Down if n > 0 => {
                let current =
                    self.highlight.as_ref().and_then(|k| self.rows.as_ref()?.iter().position(|r| &r.key == k));
                let at = match (current, key) {
                    (None, _) => {
                        let mut shown = self.lines().into_iter().skip(self.scroll);
                        shown.find_map(|l| if let Line::Row(at) = l { Some(at) } else { None }).unwrap_or(0)
                    }
                    (Some(a), KeyName::Up) => a.saturating_sub(1),
                    (Some(a), _) => (a + 1).min(n - 1),
                };
                if let Some(row) = self.rows.as_ref().and_then(|rows| rows.get(at)) {
                    self.highlight = Some(row.key.clone());
                }
                self.notice = None;
                let line = self.lines().iter().position(|l| *l == Line::Row(at)).unwrap_or(at);
                // The first row of a part brings its heading along.
                let top = line - usize::from(line > 0 && matches!(self.lines()[line - 1], Line::Head(_)));
                self.scroll = self.scroll.min(top).max((line + 1).saturating_sub(self.rows_in_view));
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn wheel(&mut self, dy: f32) {
        let step = if dy > 0.0 { -3 } else { 3 };
        if self.show_hidden {
            let max = self.hidden_entries().len().saturating_sub(self.rows_in_view);
            self.hidden_scroll = self.hidden_scroll.saturating_add_signed(step).min(max);
            return;
        }
        let max = self.lines().len().saturating_sub(self.rows_in_view);
        self.scroll = self.scroll.saturating_add_signed(step).min(max);
    }
}

#[cfg(test)]
#[path = "duplicates/tests.rs"]
mod tests;
