//! "Clean up duplicates…": sessions whose every conversation record another surviving session
//! provably holds (`claude_switch_core::duplicates`), listed with the session that holds each,
//! then the ticked ones moved to the Recycle Bin off the window's thread
//! (`claude_switch_core::delete::delete_to_bin`), which checks the bin, re-reads both content
//! digests and sibling folders right before moving, and never falls back to a permanent delete.
//! Both the scan and the delete run in background [`Job`]s. See DESIGN.md, "Clean up duplicates".

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use claude_switch_core::delete::Bin;
use claude_switch_core::duplicates::{self, Entry, FileKey, Found, Kind};
use claude_switch_core::sessions::{folder_key, folder_name};
use claude_switch_core::{Config, Refusal, Roots, Session};
use mdshared_app::job::Job;
use mdshared_ui::check::{TICK, Tick, draw_tick};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::source::Source;
use crate::state::{AppState, Target};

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
    scan: Option<(u64, Job<Vec<Found>>)>,
    /// A delete batch running off the window's thread.
    deleting: Option<Job<DeleteReport>>,
}

impl State {
    /// True while a duplicate-delete batch is still moving files off the window's thread.
    pub fn deleting(&self) -> bool {
        self.deleting.is_some()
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
    /// Why it cannot be deleted now (pinned, sleeping tab, running): shown, never ticked.
    block: Option<&'static str>,
}

/// Input for one ticked row sent to the background delete worker.
struct DeleteItem {
    id: String,
    key: RowKey,
    title: String,
    found: Found,
    moved_to: Option<String>,
    /// Already refused on the window thread before spawning (live tab, running, pinned, or list
    /// moved to another account's file).
    preflight_kept: Option<String>,
}

/// Result for one ticked row returned by the background delete worker.
enum DeleteOutcome {
    Moved {
        id: String,
        key: RowKey,
        title: String,
        folder_error: Option<(PathBuf, String)>,
        backup_error: Option<String>,
        linked_folder: Option<PathBuf>,
    },
    Kept {
        title: String,
        why: String,
    },
    /// The item disappeared without confirmation that it entered the Recycle Bin; its backup copy
    /// was preserved and is named in `why`.
    Unconfirmed {
        title: String,
        why: String,
    },
}

/// Batch result sent back from the background delete worker to the window thread.
struct DeleteReport {
    roots: Roots,
    outcomes: Vec<DeleteOutcome>,
}

pub struct DuplicatesDialog {
    /// Scan generation this dialog is waiting for; stale results with another id are dropped.
    generation: u64,
    /// `None` while the scan runs.
    rows: Option<Vec<Row>>,
    /// Ticked rows, keyed by `(account, path)`. Always empty when the list arrives.
    ticked: HashSet<RowKey>,
    /// Keyboard highlight, keyed by `(account, path)`.
    highlight: Option<RowKey>,
    /// Inline reason shown when a Delete click is stopped (e.g. a holder ticked with its copy).
    notice: Option<String>,
    scroll: usize,
    rows_in_view: usize,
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

/// Canonical path when the file exists on disk, else the path itself (for comparing holder keys
/// across symlinks/junctions).
fn physical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Collects every ticked row whose key (or physical path) is the holder of another ticked row in
/// the same batch.
fn conflicting_holder_keys(rows: &[Row], ticked: &HashSet<RowKey>) -> Vec<(RowKey, String)> {
    let mut held_keys: HashSet<&RowKey> = HashSet::new();
    let mut held_paths: HashSet<PathBuf> = HashSet::new();
    for r in rows {
        if ticked.contains(&r.key) {
            held_keys.insert(&r.found.holder_key);
            held_paths.insert(physical_path(&r.found.holder_key.file));
        }
    }
    rows.iter()
        .filter(|r| {
            ticked.contains(&r.key) && (held_keys.contains(&r.key) || held_paths.contains(&physical_path(&r.key.file)))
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

    /// Why a duplicates row cannot be ticked: running/open/pinned, or report-only (`HandedOver`).
    fn row_block(&self, id: &str, kind: Kind) -> Option<&'static str> {
        if let Some(block) = self.delete_block(id) {
            Some(block)
        } else if !kind.recyclable() {
            Some("Report only \u{2014} summary only")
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
                Some(rows) => rows.iter().map(|r| (r.key.clone(), self.row_block(&r.id, r.found.kind))).collect(),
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
        if self.duplicates.deleting() {
            self.toast("Duplicate sessions are still being moved to the Recycle Bin.".into(), Instant::now());
            return;
        }
        self.show_sessions();
        self.duplicates.cancel_scan();
        self.duplicates.generation = self.duplicates.generation.wrapping_add(1);
        let generation = self.duplicates.generation;
        self.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
            generation,
            rows: None,
            ticked: HashSet::new(),
            highlight: None,
            notice: None,
            scroll: 0,
            rows_in_view: 8,
            drawn_keys: Vec::new(),
        })));
        let Source::Real(_) = &self.source else {
            let found = demo_found(self);
            return self.duplicates_found(generation, found);
        };
        let entries: Vec<Entry> =
            self.sessions.iter().map(|s| Entry { id: s.id.clone(), key: self.row_key(s) }).collect();
        let running = self.live_running_ids();
        let known_ambiguous = self.ambiguous_ids.clone();
        let config = self.config.clone();
        let now = crate::list::now_ms();
        match Job::start(self.wake_fn(), move |cancel, _| {
            let (disk_ambiguous, partial) = claude_switch_core::sessions::ambiguous_transcript_ids(&config);
            if partial {
                // An account's projects folder could not be read: uniqueness across accounts cannot
                // be verified, so keep everything rather than risk a false match.
                return Vec::new();
            }
            let mut ambiguous = known_ambiguous;
            ambiguous.extend(disk_ambiguous);
            duplicates::scan_cancel(&entries, &running, &ambiguous, now, || cancel.cancelled()).unwrap_or_default()
        }) {
            Ok(job) => self.duplicates.scan = Some((generation, job)),
            Err(e) => {
                self.dialog = None;
                self.error("Could not scan for duplicates", e.to_string());
            }
        }
    }

    /// Applies a scan result only when it belongs to the currently open dialog's generation.
    pub fn duplicates_found(&mut self, generation: u64, found: Vec<Found>) {
        let Some(Dialog::Duplicates(d)) = &self.dialog else { return };
        if d.generation != generation || d.rows.is_some() {
            return;
        }
        let live = self.live_running_ids();
        let mut rows: Vec<Row> = found
            .into_iter()
            .filter_map(|f| {
                let low = f.id.to_ascii_lowercase();
                if live.contains(&low) || self.ambiguous_ids.contains(&low) {
                    return None;
                }
                // Match by exact (account, path) key so a refresh cannot rebind a row to another
                // account's file that shares the same session id.
                let s = self.session_by_key(&f.key).filter(|s| s.id == f.id)?;
                let holder = self.session_by_key(&f.holder_key).filter(|h| h.id == f.holder)?;
                let block = self.row_block(&s.id, f.kind);
                Some(Row {
                    key: f.key.clone(),
                    id: s.id.clone(),
                    title: self.title_of(s).to_owned(),
                    folder: s.cwd.clone(),
                    active_ms: s.last_active_ms,
                    holder: self.title_of(holder).to_owned(),
                    found: f,
                    block,
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            (a.found.kind != Kind::Copy, std::cmp::Reverse(a.active_ms), &a.key.account, &a.key.file).cmp(&(
                b.found.kind != Kind::Copy,
                std::cmp::Reverse(b.active_ms),
                &b.key.account,
                &b.key.file,
            ))
        });
        if let Some(Dialog::Duplicates(d)) = &mut self.dialog
            && d.generation == generation
        {
            d.rows = Some(rows);
            // No row is ticked by default: the user explicitly chooses what goes to the Recycle Bin.
            d.ticked.clear();
            d.notice = None;
        }
    }

    /// Starts moving the ticked sessions to the Recycle Bin on a background worker thread.
    fn start_delete_duplicates(&mut self, now: Instant, rows: Vec<Row>) {
        if self.source.is_demo() {
            return self.toast(format!("Demo: {} session(s) were not deleted", rows.len()), now);
        }
        if self.duplicates.deleting() {
            return self.toast("Duplicate sessions are still being moved to the Recycle Bin.".into(), now);
        }
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let live = self.live_running_ids();
        let count = rows.len();
        let items: Vec<DeleteItem> = rows
            .into_iter()
            .map(|row| {
                let low = row.id.to_ascii_lowercase();
                let swapped = self.by_id.get(&row.id).is_some_and(|&i| self.row_key(&self.sessions[i]) != row.key);
                let preflight_kept = if !row.found.kind.recyclable() {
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
                DeleteItem { id: row.id, key: row.key, title: row.title, found: row.found, moved_to, preflight_kept }
            })
            .collect();
        let config = self.config.clone();
        let recycle = self.recycle.clone();
        match Job::start(self.wake_fn(), move |_, _| run_delete_batch(roots, config, recycle, items)) {
            Ok(job) => {
                self.duplicates.deleting = Some(job);
                self.toast(format!("Moving {count} session(s) to the Recycle Bin\u{2026}"), now);
            }
            Err(e) => self.error("Could not delete duplicates", e.to_string()),
        }
    }

    /// Collects completed duplicate scan and delete background jobs. True when state changed.
    pub fn take_duplicates_jobs(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some((generation, job)) = &self.duplicates.scan {
            if let Some(found) = job.take() {
                let generation = *generation;
                self.duplicates.scan = None;
                self.duplicates_found(generation, found);
                changed = true;
            } else if !job.running() {
                let generation = *generation;
                self.duplicates.scan = None;
                self.duplicates_found(generation, Vec::new());
                changed = true;
            }
        }
        if let Some(job) = &self.duplicates.deleting {
            if let Some(report) = job.take() {
                self.duplicates.deleting = None;
                self.finish_delete_duplicates(now, report);
                changed = true;
            } else if !job.running() {
                self.duplicates.deleting = None;
                self.error("Duplicates not deleted", "The duplicate delete worker stopped unexpectedly.".into());
                changed = true;
            }
        }
        changed
    }

    /// Applies the background delete worker's results on the window thread and reports to the user.
    fn finish_delete_duplicates(&mut self, now: Instant, report: DeleteReport) {
        let mut done = 0usize;
        let mut needs_refresh = false;
        let mut problems = Vec::new();
        let mut removed_ids = Vec::new();
        for outcome in report.outcomes {
            match outcome {
                DeleteOutcome::Kept { title, why } => {
                    problems.push(format!("\u{201c}{title}\u{201d} was kept: {why}"));
                }
                DeleteOutcome::Unconfirmed { title, why } => {
                    needs_refresh = true;
                    problems.push(format!("\u{201c}{title}\u{201d}: {why}"));
                }
                DeleteOutcome::Moved { id, key, title, folder_error, backup_error, linked_folder } => {
                    done += 1;
                    let mut item_problems = Vec::new();
                    if let Some((folder, err)) = folder_error {
                        item_problems.push(format!("its folder {} needs attention. {err}", folder.display()));
                    }
                    if let Some(err) = backup_error {
                        item_problems.push(err);
                    }
                    if let Some(link) = linked_folder {
                        item_problems.push(format!("{} is a link and was left in place.", link.display()));
                    }
                    // Drop only the exact (account, path) that was moved.
                    let config = &self.config;
                    self.sessions
                        .retain(|s| RowKey { account: account_of(config, &s.file), file: s.file.clone() } != key);
                    if !self.sessions.iter().any(|s| s.id == id) {
                        item_problems.extend(self.duplicates_forget_metadata(
                            &report.roots,
                            &id,
                            item_problems.is_empty(),
                        ));
                    }
                    removed_ids.push(id);
                    if !item_problems.is_empty() {
                        problems.push(format!(
                            "\u{201c}{title}\u{201d} is in the Recycle Bin, but {}",
                            item_problems.join(" ")
                        ));
                    }
                }
            }
        }
        if done > 0 {
            self.duplicates_finish_dropped(&removed_ids, now);
        } else if needs_refresh {
            self.refresh(now);
        }
        if problems.is_empty() {
            self.toast(format!("Moved {done} session(s) to the Recycle Bin"), now);
        } else {
            let lead = format!("{done} session(s) moved to the Recycle Bin.");
            self.warn("Not every duplicate was deleted", format!("{lead}\n\n{}", problems.join("\n")));
        }
    }

    /// Removes marks, kept summary and closed-request notice for a session moved by duplicates
    /// cleanup (kept separate from `delete.rs` so the list's Delete stays untouched).
    fn duplicates_forget_metadata(&mut self, roots: &Roots, id: &str, clear_closed_request: bool) -> Vec<String> {
        let mut problems = Vec::new();
        self.drain_marks();
        if self.marks.forget(id) {
            if self.marks_read_only {
                problems.push("its marks were not removed: marks.json is read-only in this window.".into());
            } else if let Err(e) = self.marks.save(roots) {
                problems.push(format!("its marks were not removed yet ({e})."));
            }
        }
        self.meaning.cache.digests.remove(id);
        self.meaning.forgotten.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_owned());
        let path = claude_switch_core::meaning::Cache::path(roots);
        let mut cache = claude_switch_core::meaning::Cache::load(&path);
        if cache.digests.remove(id).is_some()
            && let Err(e) = cache.save(&path)
        {
            problems.push(format!("its kept summary was not removed ({e})."));
        }
        if clear_closed_request && problems.is_empty() {
            self.forget_closed_request(id);
        }
        problems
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
const PIN_NOT_SAVED: &str = "its pin moved to the new session, but marks.json could not be saved yet (another window was writing it), so as saved it is still pinned. Switch saves it again; delete the original by hand after that.";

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

/// Runs off the window's thread: refuses report-only rows and any item that is a holder of another
/// item in the batch, re-checks cross-account uniqueness and saved pins, checks the Recycle Bin,
/// re-reads both content digests and snapshots the sibling folder before creating a safety backup
/// and moving, and re-checks the sibling folder right before its own move via `delete_to_bin`.
fn run_delete_batch(roots: Roots, config: Config, recycle: Arc<dyn Bin>, items: Vec<DeleteItem>) -> DeleteReport {
    let mut held_keys: HashSet<RowKey> = HashSet::new();
    let mut held_paths: HashSet<PathBuf> = HashSet::new();
    for item in &items {
        if item.preflight_kept.is_none() && item.found.kind.recyclable() {
            held_keys.insert(item.found.holder_key.clone());
            held_paths.insert(physical_path(&item.found.holder_key.file));
        }
    }
    let mut outcomes = Vec::with_capacity(items.len());
    for item in items {
        if let Some(why) = item.preflight_kept {
            outcomes.push(DeleteOutcome::Kept { title: item.title, why });
            continue;
        }
        if !item.found.kind.recyclable() {
            outcomes.push(DeleteOutcome::Kept { title: item.title, why: duplicates::Kept::ReportOnly.text().into() });
            continue;
        }
        if held_keys.contains(&item.key) || held_paths.contains(&physical_path(&item.key.file)) {
            outcomes.push(DeleteOutcome::Kept {
                title: item.title,
                why: "it is the holder for another session in this batch. Delete the copy first, then scan again."
                    .into(),
            });
            continue;
        }
        let also = || {
            saved_pin_check(&roots, &item.id, item.moved_to.as_deref())?;
            let (ambiguous, partial) = claude_switch_core::sessions::ambiguous_transcript_ids(&config);
            if partial {
                return Err("could not verify all accounts' project folders. Nothing was deleted.".into());
            }
            if ambiguous.contains(&item.id.to_ascii_lowercase()) {
                return Err("another account holds a transcript with the same session id. Kept.".into());
            }
            Ok(())
        };
        let folder_snap: std::cell::RefCell<Option<duplicates::FolderSnapshot>> = std::cell::RefCell::new(None);
        // Runs after bin preflight and again after backing up, before the transcript moves.
        let verify_before_move = |plan: &claude_switch_core::delete::Plan, backup: Option<&Path>| {
            if let Some(backup) = backup {
                let file = backup.join(plan.transcript.file_name().unwrap_or_default());
                if !duplicates::file_digest(&file, item.found.digest.bytes)
                    .is_some_and(|(digest, _)| digest == item.found.digest)
                {
                    return Err("the backup transcript could not be verified. Scan again.".into());
                }
                if let Some(folder) = &plan.folder {
                    let saved = duplicates::snapshot_folder(&backup.join(folder.file_name().unwrap_or_default()));
                    let expected = folder_snap.borrow();
                    if !saved.as_ref().zip(expected.as_ref()).is_some_and(|(a, b)| a.same_contents(b)) {
                        return Err("the backup folder could not be verified. Scan again.".into());
                    }
                }
            }
            if let Some(folder) = &plan.folder {
                let snap = duplicates::snapshot_folder(folder)
                    .ok_or_else(|| "its own folder could not be verified before moving. Scan again.".to_owned())?;
                let mut expected = folder_snap.borrow_mut();
                if expected.as_ref().is_some_and(|before| *before != snap) {
                    return Err("its own folder changed while backing up. Scan again.".into());
                }
                *expected = Some(snap);
            }
            duplicates::verify_coverage(&item.found).map_err(|k| k.text().to_owned())?;
            if std::fs::canonicalize(&item.found.key.file).ok().as_deref() != Some(&plan.transcript) {
                return Err(duplicates::Kept::Changed.text().into());
            }
            if backup.is_none() {
                duplicates::verify_candidate(&item.found, &plan.transcript, crate::list::now_ms())
                    .map_err(|k| k.text().to_owned())?;
            }
            Ok(())
        };
        // Runs right before moving the sibling folder, after the transcript moved.
        let verify_folder = |folder: &Path| {
            let borrowed = folder_snap.borrow();
            let Some(expected) = borrowed.as_ref() else {
                return Err("its own folder was not snapshotted before the transcript moved".into());
            };
            duplicates::verify_folder_snapshot(folder, expected, &item.found)
        };
        match claude_switch_core::delete::delete_to_bin(
            &roots,
            &config,
            &item.id,
            &item.key.file,
            recycle.as_ref(),
            also,
            (verify_before_move, verify_folder, |file| {
                duplicates::verify_candidate_handle(&item.found, file, crate::list::now_ms())
                    .map_err(|k| k.text().to_owned())
            }),
        ) {
            Ok(outcome) => {
                let folder_error =
                    outcome.folder_error.map(|err| (outcome.plan.folder.unwrap_or_else(|| item.key.file.clone()), err));
                outcomes.push(DeleteOutcome::Moved {
                    id: item.id,
                    key: item.key,
                    title: item.title,
                    folder_error,
                    backup_error: outcome.backup_error,
                    linked_folder: outcome.plan.linked_folder,
                });
            }
            Err(Refusal::RecycleUnconfirmed(why)) => {
                outcomes.push(DeleteOutcome::Unconfirmed { title: item.title, why });
            }
            Err(e) => outcomes.push(DeleteOutcome::Kept { title: item.title, why: e.to_string() }),
        }
    }
    DeleteReport { roots, outcomes }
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
        if out.len() >= 6 {
            break;
        }
    }
    out
}

impl DuplicatesDialog {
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

    fn toggle_key(&mut self, key: &RowKey) {
        let allowed = self.rows.as_ref().is_some_and(|rows| rows.iter().any(|r| &r.key == key && r.block.is_none()));
        if allowed && !self.ticked.remove(key) {
            self.ticked.insert(key.clone());
        }
        self.notice = None;
        self.highlight = Some(key.clone());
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
        let ticked = self.ticked_count();
        let head = match &self.rows {
            None => "Scanning the transcripts\u{2026}".to_owned(),
            Some(r) if r.is_empty() => "No duplicates found.".to_owned(),
            Some(r) => format!("{} found \u{b7} {ticked} ticked", r.len()),
        };
        p.text(Face::Semibold, 13.0, x, card.y + 66.0, &head, pal.text, width);
        let list = Rect::new(x, card.y + 82.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let now = crate::list::now_ms();
        let total = self.rows.as_ref().map_or(0, Vec::len);
        let max_scroll = total.saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        self.drawn_keys.clear();
        if let Some(all) = &self.rows {
            for (slot, row) in all.iter().skip(self.scroll).take(rows).enumerate() {
                let r = Rect::new(list.x, list.y + slot as f32 * ROW_H, list.w, ROW_H);
                let hit_id = ROW + slot as u32;
                let hot = d.hover == Some(Target::Dialog(hit_id));
                let highlighted = self.highlight.as_ref() == Some(&row.key);
                let is_ticked = self.ticked.contains(&row.key);
                if (hot && row.block.is_none()) || highlighted {
                    p.rbox(r.inset(2.0), 4.0, pal.selection);
                }
                let tick = if row.block.is_some() { Tick::disabled(is_ticked) } else { Tick::new(is_ticked) };
                let tick = if highlighted { tick.with_focus() } else { tick };
                draw_tick(p, &pal, Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
                let tx = r.x + 20.0 + TICK;
                let tw = r.w - TICK - 32.0;
                let title = match row.block {
                    Some(block) => format!("{}  ({block})", row.title),
                    None => row.title.clone(),
                };
                p.text(Face::Semibold, 13.0, tx, r.y + 17.0, &title, pal.text, tw);
                let what = match row.found.kind {
                    Kind::Copy => "all in",
                    Kind::HandedOver => "handed over to",
                };
                let line = format!(
                    "{}  \u{b7}  {}  \u{b7}  {what} \u{201c}{}\u{201d}",
                    folder_name(&row.folder),
                    crate::list::ago(now, row.active_ms),
                    row.holder
                );
                p.text(Face::Ui, 12.0, tx, r.y + 35.0, &line, pal.muted, tw);
                self.drawn_keys.push(row.key.clone());
                d.hits.push((r, Target::Dialog(hit_id)));
            }
        }
        p.restore(clip);
        let (note, ink) = match &self.notice {
            Some(msg) => (msg.as_str(), pal.warn),
            None => (
                "\u{201c}All in\u{201d}: every conversation record appears in order in a longer session. \
                 \u{201c}Handed over\u{201d}: report only (the other session holds a summary, not its turns). \
                 Running sessions, live tabs, oversized or unverifiable transcripts and files changed in the \
                 last 15 minutes are left out. Nothing is ticked by default; ticked copies move to the Recycle Bin only.",
                pal.muted,
            ),
        };
        p.paragraph(Face::Ui, 12.0, x, list.bottom() + 10.0, width, note, ink);
        let disabled: &[u32] = if ticked == 0 { &[OK] } else { &[] };
        d.footer_disabled(p, footer, &[("Delete", false, OK), ("Cancel", true, CANCEL)], disabled);
    }

    /// A click on `id`; the dialog stays unless it was Delete or Cancel.
    pub(crate) fn click(mut self: Box<Self>, st: &mut AppState, now: Instant, id: u32) {
        match id {
            CANCEL => st.duplicates.cancel_scan(),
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
                             Review what is ticked and press Delete again.",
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
                if let Some(key) = self.drawn_keys.get((id - ROW) as usize).cloned() {
                    self.toggle_key(&key);
                }
                st.dialog = Some(Dialog::Duplicates(self));
            }
            _ => st.dialog = Some(Dialog::Duplicates(self)),
        }
    }

    /// Up and Down move the highlight, Space ticks it. True when the key was used.
    pub(crate) fn key(&mut self, key: &KeyName) -> bool {
        let n = self.rows.as_ref().map_or(0, Vec::len);
        match key {
            KeyName::Space => {
                if let Some(k) = self.highlight.clone() {
                    self.toggle_key(&k);
                }
            }
            KeyName::Up | KeyName::Down if n > 0 => {
                let current =
                    self.highlight.as_ref().and_then(|k| self.rows.as_ref()?.iter().position(|r| &r.key == k));
                let at = match (current, key) {
                    (None, _) => self.scroll.min(n - 1),
                    (Some(a), KeyName::Up) => a.saturating_sub(1),
                    (Some(a), _) => (a + 1).min(n - 1),
                };
                if let Some(row) = self.rows.as_ref().and_then(|rows| rows.get(at)) {
                    self.highlight = Some(row.key.clone());
                }
                if at < self.scroll {
                    self.scroll = at;
                } else if at >= self.scroll + self.rows_in_view {
                    self.scroll = at + 1 - self.rows_in_view;
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn wheel(&mut self, dy: f32) {
        let max = self.rows.as_ref().map_or(0, Vec::len).saturating_sub(self.rows_in_view);
        let step = if dy > 0.0 { -3 } else { 3 };
        self.scroll = self.scroll.saturating_add_signed(step).min(max);
    }
}

#[cfg(test)]
#[path = "duplicates/tests.rs"]
mod tests;
