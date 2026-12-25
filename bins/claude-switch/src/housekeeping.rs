//! "Housekeeping…": what is left behind, with sizes (`claude_switch_core::housekeeping`, DESIGN.md
//! "Housekeeping"), grouped by kind and filtered by whether it can go. Rows are ticked and moved to
//! the Recycle Bin after one question; a row that cannot go says why. The inventory and the moves
//! run off the window thread, and each move looks again at what is in use right before it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_core::compact::{HandoverMarker, HandoverNote};
use claude_switch_core::housekeeping::remove::{self, Removal};
use claude_switch_core::housekeeping::{
    self as hk, Build, Drive, Found, GroupKind, ItemAction, Loose, OrphanMark, Places, Report, ReportItem, Safety,
    Worktree, size_text,
};
use claude_switch_core::marks::Marks;
use mdshared_app::job::Job;
use mdshared_ui::check::{TICK, Tick, draw_tick, draw_tick_state};
use mdshared_ui::controls::checkbox::State as TickState;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};
use mdshared_ui::segments::{self, Segment};

use crate::dialogs::{CANCEL, Dialog, Draw, Pending};
use crate::source::Source;
use crate::state::{AppState, Msg, PollJob, Target, poll_job};

pub const COMMAND: u32 = 253;
pub const LABEL: &str = "Housekeeping…";
const AGAIN: u32 = 45;
pub const REMOVE: u32 = 46;
const FILTER: u32 = 50;
const ROW_H: f32 = 62.0;
const REMOVE_ROW: u32 = 1 << 25;
const PICK_GROUP: u32 = 1 << 26;
const PICK_ROW: u32 = 1 << 27;
const TOGGLE_GROUP: u32 = 1 << 28;
const OPEN_ROW: u32 = 1 << 29;
const COPY_ROW: u32 = 1 << 30;
const COPY_FAILED: &str = "Could not copy text to the clipboard. Try again.";

/// What a background job sends the window.
pub struct Update {
    generation: u64,
    found: Found,
    marks: Vec<OrphanMark>,
    marks_total: usize,
}

#[derive(Clone, Debug)]
enum Line {
    Head {
        kind: GroupKind,
        title: &'static str,
        detail: String,
        expanded: bool,
    },
    Item(Box<ReportItem>),
    /// A plain line of guidance or an error.
    Note {
        text: String,
        error: bool,
    },
}

/// Which rows are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Removable,
    Reported,
}

const FILTERS: [(Filter, &str); 3] =
    [(Filter::All, "All"), (Filter::Removable, "Can be removed"), (Filter::Reported, "Only reported")];

impl Filter {
    fn shows(self, item: &ReportItem) -> bool {
        match self {
            Filter::All => true,
            Filter::Removable => item.removal.is_ok(),
            Filter::Reported => item.removal.is_err(),
        }
    }
}

/// A chosen row: what goes, how the page names it and how large it is.
#[derive(Clone, Debug)]
pub struct Pick {
    kind: GroupKind,
    removal: Removal,
    title: String,
    size: u64,
}

/// Rows on their way to the Recycle Bin, one after the other.
pub struct Work {
    waiting: VecDeque<Pick>,
    moving: Option<(Pick, Job<Result<(), String>>)>,
    total: usize,
    moved: usize,
    bytes: u64,
    kept: Vec<(Pick, String)>,
    /// When the window was first asked to close meanwhile.
    closing: Option<Instant>,
}

/// How long a window that is asked to close waits for a move. The checks stop at once and Git has a
/// shorter limit, so only a shell that hangs takes longer; it would hold the window for good.
const CLOSE_WAIT: Duration = Duration::from_secs(35);

/// The page, kept behind its question, and the rows the question is about.
#[derive(Clone)]
pub struct Asked {
    page: Arc<std::sync::Mutex<Option<Box<Housekeeping>>>>,
    picks: Vec<Pick>,
}

impl std::fmt::Debug for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Asked").field("picks", &self.picks).finish_non_exhaustive()
    }
}

impl Work {
    fn progress(&self) -> String {
        format!("Moving {} of {} to the Recycle Bin…", self.total - self.waiting.len(), self.total)
    }
}

pub struct Housekeeping {
    looking: bool,
    generation: u64,
    report: Option<Report>,
    expanded: HashSet<GroupKind>,
    expanded_initialized: bool,
    lines: Vec<Line>,
    scroll: usize,
    rows_in_view: usize,
    copy: CopyState,
    open_notice: Option<Result<&'static str, String>>,
    filter: Filter,
    ticked: HashSet<Removal>,
    /// The row the keyboard is on.
    at: Option<usize>,
    /// Why the row chosen last cannot be ticked, or what became of the last removal.
    why: Option<String>,
    /// What stayed when it was to be removed, and why. A later look may find that it cannot go.
    kept: HashMap<PathBuf, String>,
    /// Something went while the list was still being made, which may show it.
    outdated: bool,
    /// How far a removal is ("Moving 2 of 5…"); nothing can be ticked meanwhile.
    moving: Option<String>,
}

enum CopyState {
    Ready,
    Copying(u64),
    Done(Result<(), &'static str>),
}

pub(crate) struct ClipboardJob {
    text: String,
    complete: Box<dyn FnOnce(Result<(), &'static str>) + Send>,
}

fn start_clipboard_worker(
    mut copy: impl FnMut(&str) -> Result<(), &'static str> + Send + 'static,
) -> std::io::Result<mpsc::Sender<ClipboardJob>> {
    let (send, receive) = mpsc::channel::<ClipboardJob>();
    std::thread::Builder::new().name("housekeeping-clipboard".into()).spawn(move || {
        for job in receive {
            (job.complete)(copy(&job.text));
        }
    })?;
    Ok(send)
}

impl AppState {
    pub fn ask_housekeeping(&mut self) {
        let mut d = Box::new(Housekeeping::new());
        self.housekeeping_look(&mut d);
        // The page may have been closed while something still moves.
        d.moving = self.housekeeping_work.as_ref().map(Work::progress);
        self.dialog = Some(Dialog::Housekeeping(d));
    }

    /// The folders that an open tab in this window works in.
    fn tab_busy_folders(&self) -> Vec<PathBuf> {
        self.tabs
            .list
            .iter()
            .flat_map(|t| t.cwd.iter().chain(&t.folder).chain(t.panes.folders.iter().map(|(_, folder)| folder)))
            .filter(|p| !p.as_os_str().is_empty())
            .cloned()
            .collect()
    }

    /// The folders that a running session or an open tab works in.
    fn busy_folders(&self) -> Vec<PathBuf> {
        self.running
            .iter()
            .map(|r| r.cwd.clone())
            .chain(self.tab_busy_folders())
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    }

    /// The sessions (lower case) that run or are open in a tab, sleeping ones too, and those they
    /// were handed over from: their notes may still be read.
    fn housekeeping_active(&self) -> HashSet<String> {
        let mut out: HashSet<String> = self.live_running_ids();
        out.extend(
            self.tabs
                .list
                .iter()
                .flat_map(|tab| tab.session.iter().chain(&tab.resume_id).chain(&tab.last_verified))
                .map(String::as_str)
                .chain(self.tabs.list.iter().filter_map(|tab| tab.native_session_id()))
                .map(str::to_ascii_lowercase),
        );
        let from: Vec<String> =
            out.iter().filter_map(|id| self.marks.handover_from(id)).map(str::to_ascii_lowercase).collect();
        out.extend(from);
        out
    }

    /// What this window knows of the folders and sessions in use, and where to look.
    fn housekeeping_places(&self, roots: &claude_switch_core::Roots) -> Places {
        let places = Places {
            folders: self.sessions.iter().map(|s| s.cwd.clone()).filter(|p| !p.as_os_str().is_empty()).collect(),
            busy: self.busy_folders(),
            active: self.housekeeping_active(),
            build_roots: self.config.build_folders.iter().map(PathBuf::from).filter(|p| p.is_absolute()).collect(),
            ..Places::default()
        };
        // Tests never look at this machine's own build output (`CARGO_TARGET_DIR`).
        #[cfg(not(test))]
        return places.with_environment(&roots.home);
        #[cfg(test)]
        Places { home: Some(roots.home.clone()), cargo_config_root: roots.home.parent().map(PathBuf::from), ..places }
    }

    /// Moves `picks` to the Recycle Bin, one after the other.
    fn start_housekeeping_removal(&mut self, now: Instant, picks: Vec<Pick>) {
        if self.source.is_demo() {
            return self.toast(format!("Demo: {} item(s) were not removed", picks.len()), now);
        }
        if self.housekeeping_work.is_some() {
            return self.toast("Housekeeping is still moving something. Nothing more was started.".into(), now);
        }
        if picks.is_empty() {
            return;
        }
        self.housekeeping_work = Some(Work {
            total: picks.len(),
            waiting: picks.into(),
            moving: None,
            moved: 0,
            bytes: 0,
            kept: Vec::new(),
            closing: None,
        });
        self.next_housekeeping_removal(now);
    }

    /// Starts the next move with what is in use now, not when the list was made or confirmed.
    fn next_housekeeping_removal(&mut self, now: Instant) {
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let here = self.housekeeping_places(&roots);
        let (config, bin, wake) = (self.config.clone(), Arc::clone(&self.recycle), self.wake_fn());
        let Some(work) = &mut self.housekeeping_work else { return };
        let Some(pick) = work.waiting.pop_front() else { return self.finish_housekeeping_removal(now) };
        let removal = pick.removal.clone();
        let job = Job::start(wake, move |cancel, _| {
            // Sessions started since, by another window or a terminal, are in the records on disk.
            let in_use = || {
                let mut places = here.clone();
                remove::add_in_use(&roots, &config, &mut places)?;
                Ok(places)
            };
            remove::remove(&removal, &roots, &in_use, bin.as_ref(), &|| cancel.cancelled())
        });
        match job {
            Ok(job) => work.moving = Some((pick, job)),
            Err(e) => {
                work.kept.push((pick, format!("The move could not be started ({e}).")));
                work.kept.extend(work.waiting.drain(..).map(|pick| (pick, "It was not tried.".to_owned())));
                return self.finish_housekeeping_removal(now);
            }
        }
        let text = work.progress();
        if let Some(Dialog::Housekeeping(d)) = &mut self.dialog {
            d.moving = Some(text);
        }
    }

    /// Collects a finished move and starts the next. True when something changed.
    pub fn take_housekeeping_jobs(&mut self, now: Instant) -> bool {
        let Some(work) = &mut self.housekeeping_work else { return false };
        let Some((_, job)) = &work.moving else { return false };
        let outcome = poll_job(job);
        if matches!(outcome, PollJob::Pending) {
            return false;
        }
        let Some((pick, _)) = work.moving.take() else { return false };
        let result = match outcome {
            PollJob::Done(result) => result,
            _ => Err("The move stopped unexpectedly. Look at the folder and the Recycle Bin.".into()),
        };
        match result {
            Ok(()) => {
                work.moved += 1;
                work.bytes += pick.size;
                if let Some(Dialog::Housekeeping(d)) = &mut self.dialog {
                    d.removed(&pick.removal);
                }
            }
            Err(why) => work.kept.push((pick, why)),
        }
        self.next_housekeeping_removal(now);
        true
    }

    /// Whether the window has to wait for a move before it closes. Asking stops the checks that run
    /// and everything that waits, so it does not have to for long.
    pub fn housekeeping_holds_close(&mut self, now: Instant) -> bool {
        let Some(work) = &mut self.housekeeping_work else { return false };
        let asked = *work.closing.get_or_insert(now);
        work.kept.extend(work.waiting.drain(..).map(|pick| (pick, "The window was asked to close first.".to_owned())));
        if let Some((_, job)) = &work.moving {
            job.cancel();
        }
        now.saturating_duration_since(asked) < CLOSE_WAIT
    }

    fn finish_housekeeping_removal(&mut self, now: Instant) {
        let Some(work) = self.housekeeping_work.take() else { return };
        let done = format!("Moved {} item(s), {}, to the Recycle Bin", work.moved, size_text(work.bytes));
        if work.kept.is_empty() {
            self.toast(done.clone(), now);
        }
        if let Some(Dialog::Housekeeping(mut d)) = self.dialog.take_if(|d| matches!(d, Dialog::Housekeeping(_))) {
            d.moving = None;
            if d.looking || d.outdated {
                self.housekeeping_look(&mut d);
            }
            d.why = Some(if work.kept.is_empty() {
                format!("{done}. The space is free once you empty it.")
            } else {
                format!("{done}. {} stayed; click one to read why.", work.kept.len())
            });
            d.kept.extend(work.kept.into_iter().map(|(pick, why)| (pick.removal.path().to_owned(), why)));
            self.dialog = Some(Dialog::Housekeeping(d));
        } else if !work.kept.is_empty() {
            let kept: Vec<String> = work
                .kept
                .iter()
                .map(|(pick, why)| format!("{} stayed. {why}", pick.removal.path().display()))
                .collect();
            self.warn("Not everything was removed", format!("{done}.\n\n{}", kept.join("\n")));
        }
    }

    /// The answer to the question; the page comes back either way.
    pub fn housekeeping_answered(&mut self, now: Instant, asked: Asked, yes: bool) {
        if let Some(mut page) = asked.page.lock().ok().and_then(|mut page| page.take()) {
            // The answer to a copy that ran behind the question went nowhere.
            if matches!(page.copy, CopyState::Copying(_)) {
                page.copy = CopyState::Ready;
            }
            self.dialog = Some(Dialog::Housekeeping(page));
        }
        if yes {
            if let Some(Dialog::Housekeeping(d)) = &mut self.dialog {
                d.ticked.clear();
                d.kept.clear();
                d.why = None;
            }
            self.start_housekeeping_removal(now, asked.picks);
        }
    }

    /// Looks, off the window's thread when there is one.
    fn housekeeping_look(&mut self, d: &mut Housekeeping) {
        self.housekeeping_gen = self.housekeeping_gen.wrapping_add(1);
        let generation = self.housekeeping_gen;
        d.generation = generation;
        d.looking = true;
        d.report = None;
        d.lines.clear();
        d.scroll = 0;
        d.open_notice = None;
        d.ticked.clear();
        d.kept.clear();
        d.outdated = false;
        d.at = None;
        d.why = None;
        if !matches!(d.copy, CopyState::Copying(_)) {
            d.copy = CopyState::Ready;
        }
        let update = match &self.source {
            Source::Real(roots) => {
                let roots = roots.clone();
                let config = self.config.clone();
                let known = self.housekeeping_known_ids();
                let here = self.housekeeping_places(&roots);
                self.housekeeping_run(generation, move || {
                    let listed = Marks::load_for_inventory(&roots);
                    let mut places = here;
                    let told = remove::add_in_use(&roots, &config, &mut places);
                    let mut found = hk::scan(&places, &roots, &config, &known);
                    if listed.is_ok() {
                        found.problems.extend(told.err());
                    }
                    let listed = match listed {
                        Ok(listed) => listed,
                        Err(e) => {
                            found.problems.push(format!("Could not read marks.json: {e}"));
                            Marks::default()
                        }
                    };
                    let marks = if found.transcripts_complete {
                        listed
                            .stale(&|id| found.present.contains(id))
                            .into_iter()
                            .map(|id| {
                                let name = listed.name(&id).map(str::to_owned);
                                OrphanMark { id, name }
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    Update { generation, found, marks, marks_total: listed.session_count() }
                })
            }
            Source::Demo => Some(Update {
                generation,
                found: demo(),
                marks: vec![OrphanMark {
                    id: "12345678-0000-4000-8000-000000000001".into(),
                    name: Some("Tile cache review".into()),
                }],
                marks_total: 1,
            }),
        };
        if let Some(update) = update {
            d.apply(update);
        }
    }

    /// Runs `job` off the window's thread, its answer coming as a message; without a window
    /// (tests), here, its answer returned.
    fn housekeeping_run(&self, generation: u64, job: impl FnOnce() -> Update + Send + 'static) -> Option<Update> {
        let Some(proxy) = self.proxy.clone() else { return Some(job()) };
        std::thread::spawn(move || {
            let update = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or_else(|_| Update {
                generation,
                found: Found { problems: vec!["The scan stopped unexpectedly".into()], ..Found::default() },
                marks: Vec::new(),
                marks_total: 0,
            });
            if let Ok(proxy) = proxy.lock() {
                proxy.send(Msg::Housekeeping(Box::new(update)));
            }
        });
        None
    }

    pub fn housekeeping_update(&mut self, update: Update) {
        if let Some(Dialog::Housekeeping(d)) = &mut self.dialog {
            d.apply(update);
        }
    }

    pub fn housekeeping_copied(&mut self, generation: u64, result: Result<(), &'static str>) {
        if let Some(Dialog::Housekeeping(d)) = &mut self.dialog
            && matches!(d.copy, CopyState::Copying(pending) if pending == generation)
        {
            d.copy = CopyState::Done(result);
        }
    }

    fn queue_housekeeping_copy(&mut self, job: ClipboardJob) -> bool {
        if self.housekeeping_clipboard.is_none() {
            self.housekeeping_clipboard = start_clipboard_worker(crate::view::chat::copy_text).ok();
        }
        if self.housekeeping_clipboard.as_ref().is_some_and(|worker| worker.send(job).is_ok()) {
            return true;
        }
        self.housekeeping_clipboard = None;
        false
    }

    fn housekeeping_known_ids(&self) -> HashSet<String> {
        self.by_id
            .keys()
            .map(String::as_str)
            .chain(self.tabs.list.iter().flat_map(|tab| tab.session.iter().chain(&tab.resume_id)).map(String::as_str))
            .chain(self.compact.imports.iter().map(|job| job.session.id.as_str()))
            .map(str::to_ascii_lowercase)
            .collect()
    }
}

impl Housekeeping {
    fn new() -> Self {
        Self {
            looking: true,
            generation: 0,
            report: None,
            expanded: HashSet::new(),
            expanded_initialized: false,
            lines: Vec::new(),
            scroll: 0,
            rows_in_view: 8,
            copy: CopyState::Ready,
            open_notice: None,
            filter: Filter::All,
            ticked: HashSet::new(),
            at: None,
            why: None,
            kept: HashMap::new(),
            outdated: false,
            moving: None,
        }
    }

    fn apply(&mut self, update: Update) {
        if self.looking && update.generation == self.generation {
            let report = hk::report(&update.found, &update.marks, update.marks_total);
            if !self.expanded_initialized {
                self.expanded = report.groups.iter().filter(|g| g.default_expanded).map(|g| g.kind).collect();
                self.expanded_initialized = true;
            }
            self.report = Some(report);
            self.rebuild_lines();
            self.looking = false;
        }
    }

    fn rebuild_lines(&mut self) {
        self.lines.clear();
        let Some(report) = &self.report else { return };
        for group in &report.groups {
            let shown: Vec<&ReportItem> = group.items.iter().filter(|item| self.filter.shows(item)).collect();
            // A filter shows what it is about: no empty groups.
            if self.filter != Filter::All && shown.is_empty() {
                continue;
            }
            let expanded = self.expanded.contains(&group.kind);
            self.lines.push(Line::Head {
                kind: group.kind,
                title: group.title,
                detail: group.header_detail(),
                expanded,
            });
            if !expanded {
                continue;
            }
            if let Some(hint) = group.empty_hint.filter(|_| shown.is_empty()) {
                self.lines.push(Line::Note { text: hint.into(), error: false });
            }
            self.lines.extend(shown.into_iter().cloned().map(Box::new).map(Line::Item));
        }
        self.lines.extend(report.problems.iter().map(|p| Line::Note { text: p.clone(), error: true }));
        let max_scroll = self.lines.len().saturating_sub(self.rows_in_view);
        self.scroll = self.scroll.min(max_scroll);
        self.at = self.at.filter(|_| !self.lines.is_empty()).map(|at| at.min(self.lines.len() - 1));
    }

    fn removed(&mut self, removal: &Removal) {
        match &mut self.report {
            Some(report) => report.removed(removal),
            None => self.outdated = true,
        }
        self.rebuild_lines();
    }

    /// The rows of `kind` (or all) that can go and that the filter shows, in open groups or not.
    fn removable(&self, kind: Option<GroupKind>) -> Vec<Pick> {
        let groups = self.report.iter().flat_map(|report| &report.groups);
        groups
            .filter(|group| kind.is_none_or(|kind| kind == group.kind))
            .flat_map(|group| group.items.iter().map(|item| (group.kind, item)))
            .filter(|(_, item)| self.filter.shows(item))
            .filter_map(|(kind, item)| {
                let removal = item.removal.clone().ok()?;
                Some(Pick { kind, removal, title: item.title.clone(), size: item.size })
            })
            .collect()
    }

    /// What is ticked. A folder inside another ticked one goes with it, and is not counted twice.
    fn picks(&self) -> Vec<Pick> {
        let mut picks = self.removable(None);
        picks.retain(|pick| self.ticked.contains(&pick.removal));
        let folders: Vec<PathBuf> = picks.iter().map(|pick| pick.removal.path().to_owned()).collect();
        picks.retain(|pick| pick.removal.path().ancestors().skip(1).all(|outer| !folders.iter().any(|f| f == outer)));
        picks
    }

    fn group_state(&self, kind: GroupKind) -> Option<TickState> {
        let all = self.removable(Some(kind));
        let ticked = all.iter().filter(|pick| self.ticked.contains(&pick.removal)).count();
        (!all.is_empty()).then_some(match ticked {
            0 => TickState::Unchecked,
            n if n == all.len() => TickState::Checked,
            _ => TickState::Mixed,
        })
    }

    /// Ticks all of `kind` (or everything shown), or none when all were ticked.
    fn tick_all(&mut self, kind: Option<GroupKind>) {
        let all = self.removable(kind);
        let whole = all.iter().all(|pick| self.ticked.contains(&pick.removal));
        for pick in all {
            if whole {
                self.ticked.remove(&pick.removal);
            } else {
                self.ticked.insert(pick.removal);
            }
        }
    }

    /// Ticks or unticks a row, or says why it cannot go.
    fn tick(&mut self, at: usize) {
        self.at = Some(at);
        self.why = self.item(at).and_then(|item| self.stayed(item)).cloned();
        match self.item(at).map(|item| item.removal.clone()) {
            Some(Ok(removal)) => {
                if !self.ticked.remove(&removal) {
                    self.ticked.insert(removal);
                }
            }
            Some(Err(why)) => {
                self.why.get_or_insert(why);
            }
            None => {}
        }
    }

    /// Why the row stayed when it was to go.
    fn stayed(&self, item: &ReportItem) -> Option<&String> {
        let own = match (&item.removal, &item.action) {
            (Ok(removal), _) => removal.path(),
            (Err(_), ItemAction::CopyPath(path)) => path,
            _ => return None,
        };
        self.kept.get(own)
    }

    fn tick_head(&mut self, at: usize) {
        self.at = Some(at);
        self.why = None;
        if let Some(Line::Head { kind, .. }) = self.lines.get(at) {
            self.tick_all(Some(*kind));
        }
    }

    fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.scroll = 0;
        self.at = None;
        self.why = None;
        self.rebuild_lines();
        // What the filter hides must not go unseen.
        let shown: HashSet<Removal> = self.removable(None).into_iter().map(|pick| pick.removal).collect();
        self.ticked.retain(|removal| shown.contains(removal));
    }

    fn toggle_group(&mut self, kind: GroupKind) {
        if !self.expanded.remove(&kind) {
            self.expanded.insert(kind);
        }
        self.rebuild_lines();
    }

    fn item(&self, at: usize) -> Option<&ReportItem> {
        match self.lines.get(at) {
            Some(Line::Item(item)) => Some(item),
            _ => None,
        }
    }
}

/// What the question says of a worktree: what of it is saved and where, and what is not.
fn worktree_text(branch: &str, commit: &str, merged_into: &str, ignored: &[PathBuf]) -> String {
    let commit = commit.get(..9).unwrap_or(commit);
    let mut text = format!(
        "Its files equal commit {commit} of branch {branch}, which is in {merged_into} and on the remote. \
         The branch stays.\n"
    );
    text.push_str(&match ignored.len() {
        0 => "It holds no other files.\n".to_owned(),
        1 => "This ignored file is in no commit and is gone once the Recycle Bin is emptied:\n".to_owned(),
        n => format!("These {n} ignored files are in no commit and are gone once the Recycle Bin is emptied:\n"),
    });
    for file in ignored {
        text.push_str(&format!("  {}\n", hk::shown_path(file)));
    }
    text
}

/// What `--demo` shows: made up, nothing on this computer.
fn demo() -> Found {
    let p =
        |s: &str| PathBuf::from(if cfg!(windows) { format!(r"C:\Users\demo\{s}") } else { format!("/home/demo/{s}") });
    let drive = PathBuf::from(if cfg!(windows) { r"D:\" } else { "/" });
    let tree = |path: &str, branch: &str, merged: bool, unpushed: usize, size: u64| Worktree {
        repo: p("src/tiles"),
        path: p(path),
        branch: Some(branch.into()),
        base: Some("main".into()),
        merged: Some(merged),
        compared: vec!["main".into()],
        unpushed,
        locked: false,
        prunable: false,
        gone: false,
        size,
        busy: false,
        history_error: None,
        head: String::new(),
        removal: None,
    };
    let build =
        Build { path: drive.join("cargo-build").join("tiles"), drive: drive.clone(), size: 14_800_000_000, kept: None };
    Found {
        worktrees: vec![
            tree("src/tiles/.claude/worktrees/cache", "cache", true, 0, 2_400_000_000),
            tree("src/tiles-eviction", "eviction", false, 3, 310_000_000),
        ],
        loose: vec![Loose {
            path: p("src/tiles-old"),
            repo: Some(p("src/tiles")),
            size: 1_100_000_000,
            busy: false,
            error: None,
        }],
        builds: vec![build],
        drives: vec![Drive { root: drive, free: 61_000_000_000, total: 512_000_000_000 }],
        notes: (0..3)
            .map(|k| HandoverNote {
                path: p(&format!("AppData/Roaming/claude-switch/handover/{k}0000000-note.md")),
                size: 9_000,
                marker: if k == 0 { HandoverMarker::Unopened } else { HandoverMarker::Absent },
            })
            .collect(),
        transcripts_complete: true,
        ..Found::default()
    }
}

impl Housekeeping {
    pub(crate) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let pal = d.pal;
        let fixed = 164.0 + DIALOG_FOOTER;
        let rows = (((h - 48.0 - fixed) / ROW_H).floor() as usize).clamp(3, 11);
        self.rows_in_view = rows;
        let card = dialog_card(760.0, fixed + rows as f32 * ROW_H, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Housekeeping");
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;

        let summary_line = if self.looking {
            "Looking at worktrees, notes, marks and build output…"
        } else {
            self.report.as_ref().map_or("", |r| r.summary.as_str())
        };
        let summary_color = if self.looking { pal.muted } else { pal.text };
        let summary_face = if self.looking { Face::Ui } else { Face::Semibold };
        p.text(summary_face, 12.5, x, card.y + 60.0, summary_line, summary_color, width);

        let count = |filter: Filter| {
            let groups = self.report.iter().flat_map(|report| &report.groups);
            groups.flat_map(|group| &group.items).filter(|item| filter.shows(item)).count() as u64
        };
        let filters = FILTERS.map(|(filter, label)| Segment::new(label).with_count(count(filter)));
        let bar = segments::bar_width_with(p, &filters).min(width);
        let bar = Rect::new(x, card.y + 74.0, bar, 26.0);
        let chosen = FILTERS.iter().position(|(filter, _)| *filter == self.filter);
        let hovered = (0..FILTERS.len()).find(|k| d.hover == Some(Target::Dialog(FILTER + *k as u32)));
        for (k, r) in segments::draw_selector_with(p, &pal, bar, &filters, chosen, hovered).into_iter().enumerate() {
            d.hits.push((r, Target::Dialog(FILTER + k as u32)));
        }

        let list = Rect::new(x, card.y + 108.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let max_scroll = self.lines.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        let idle = !self.looking && self.moving.is_none();
        let lines: Vec<(usize, Line)> = self.lines.iter().cloned().enumerate().skip(self.scroll).take(rows).collect();
        for (k, line) in lines {
            let r = Rect::new(list.x, list.y + (k - self.scroll) as f32 * ROW_H, list.w, ROW_H);
            let on = self.at == Some(k);
            let tick_box = Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK);
            let focus = |tick: Tick| if on { tick.with_focus() } else { tick };
            match line {
                Line::Head { kind, title, detail, expanded } => {
                    let target = Target::Dialog(TOGGLE_GROUP + k as u32);
                    p.fill(r, pal.pane);
                    if d.hover == Some(target) || on {
                        p.rbox(r.inset(2.0), 4.0, pal.hover);
                    }
                    d.hits.push((r, target));
                    if let Some(state) = self.group_state(kind) {
                        let tick = if idle { Tick::new(false) } else { Tick::disabled(false) };
                        draw_tick_state(p, &pal, tick_box, state, focus(tick));
                        if idle {
                            let hit = Rect::new(r.x, r.y, TICK + 20.0, r.h);
                            d.hits.push((hit, Target::Dialog(PICK_GROUP + k as u32)));
                        }
                    }
                    let left = r.x + TICK + 32.0;
                    glyph::draw_disclosure(p, left, r.cy(), 12.0, if expanded { 1.0 } else { 0.0 }, pal.muted);
                    let left = left + 14.0;
                    p.text(Face::Semibold, 13.0, left, r.y + 20.0, title, pal.text, r.right() - 12.0 - left);
                    p.text(Face::Ui, 12.0, left, r.y + 39.0, &detail, pal.muted, r.right() - 12.0 - left);
                    p.fill(Rect::new(r.x, r.bottom() - p.px(), r.w, p.px()), pal.line);
                }
                Line::Note { text, error } => {
                    let colour = if error { pal.danger } else { pal.muted };
                    p.text(Face::Ui, 12.0, r.x + 20.0, r.cy(), &text, colour, r.w - 32.0);
                    p.fill(Rect::new(r.x + 10.0, r.bottom() - p.px(), r.w - 20.0, p.px()), pal.line);
                }
                Line::Item(item) => {
                    let target = Target::Dialog(PICK_ROW + k as u32);
                    if on || d.hover == Some(target) && idle && item.removal.is_ok() {
                        p.rbox(r.inset(2.0), 4.0, pal.hover);
                    }
                    d.hits.push((r, target));
                    // Only a row that can go has a box; the others say why when they are chosen.
                    if let Ok(removal) = &item.removal {
                        let ticked = self.ticked.contains(removal);
                        let tick = if idle { Tick::new(ticked) } else { Tick::disabled(ticked) };
                        draw_tick(p, &pal, tick_box, focus(tick));
                    }
                    let kept = self.stayed(&item);
                    let tx = r.x + TICK + 24.0;
                    let size = if item.size > 0 { size_text(item.size) } else { String::new() };
                    let sw = if size.is_empty() { 0.0 } else { p.measure(Face::Semibold, 12.0, &size) + 12.0 };
                    let tw = (r.right() - 12.0 - sw - tx).max(0.0);
                    p.text(Face::Ui, 13.0, tx, r.y + 16.0, &item.title, pal.text, tw);
                    if !size.is_empty() {
                        p.text_right(Face::Semibold, 12.0, r.right() - 12.0, r.y + 16.0, &size, pal.text);
                    }

                    let summary_color = match item.safety {
                        _ if kept.is_some() => pal.warn,
                        Safety::LikelySafe => pal.text,
                        Safety::Unknown => pal.muted,
                        Safety::Keep => pal.warn,
                    };
                    let summary = kept.map_or_else(|| item.summary.clone(), |why| format!("Stayed: {why}"));
                    p.text(Face::Ui, 12.0, tx, r.y + 34.0, &summary, summary_color, (r.right() - 12.0 - tx).max(0.0));

                    // Right-aligned row actions.
                    let mut right_edge = r.right() - 8.0;
                    if item.removal.is_ok() && idle {
                        let label = "Remove…";
                        let bw = p.measure(Face::Ui, 12.0, label) + 18.0;
                        let button = Rect::new(right_edge - bw, r.y + 40.0, bw, 20.0);
                        let target = Target::Dialog(REMOVE_ROW + k as u32);
                        if d.hover == Some(target) {
                            p.rbox(button, 4.0, pal.selection);
                        }
                        p.text(Face::Ui, 12.0, button.x + 9.0, button.cy(), label, pal.text, button.w - 12.0);
                        d.hits.push((button, target));
                        right_edge = button.x - 6.0;
                    }
                    let copy_label = match item.action {
                        ItemAction::CopyPath(_) => Some("Copy path"),
                        ItemAction::CopyCommand(_) => Some("Copy command"),
                        ItemAction::Info => None,
                    };
                    if let Some(label) = copy_label
                        && !matches!(self.copy, CopyState::Copying(_))
                    {
                        let bw = (p.measure(Face::Ui, 12.0, label) + 18.0).max(80.0);
                        let button = Rect::new(right_edge - bw, r.y + 40.0, bw, 20.0);
                        let target = Target::Dialog(COPY_ROW + k as u32);
                        if d.hover == Some(target) {
                            p.rbox(button, 4.0, pal.selection);
                        }
                        p.text(Face::Ui, 12.0, button.x + 9.0, button.cy(), label, pal.text, button.w - 12.0);
                        d.hits.push((button, target));
                        right_edge = button.x - 6.0;
                    }
                    if cfg!(windows) && item.open_folder.is_some() {
                        let label = "Open folder";
                        let bw = (p.measure(Face::Ui, 12.0, label) + 18.0).max(84.0);
                        let button = Rect::new(right_edge - bw, r.y + 40.0, bw, 20.0);
                        let target = Target::Dialog(OPEN_ROW + k as u32);
                        if d.hover == Some(target) {
                            p.rbox(button, 4.0, pal.selection);
                        }
                        p.text(Face::Ui, 12.0, button.x + 9.0, button.cy(), label, pal.text, button.w - 12.0);
                        d.hits.push((button, target));
                        right_edge = button.x - 6.0;
                    }

                    if let Some(path_note) = &item.path_note {
                        let note_w = (right_edge - 8.0 - tx).max(0.0);
                        if note_w > 20.0 {
                            p.text(Face::Ui, 11.5, tx, r.y + 51.0, path_note, pal.faint, note_w);
                        }
                    }
                    p.fill(Rect::new(r.x + 10.0, r.bottom() - p.px(), r.w - 20.0, p.px()), pal.line);
                }
            }
        }
        p.restore(clip);
        if let Some((track, thumb)) =
            mdshared_ui::scroll::scrollbar(list, self.lines.len() as f32 * ROW_H, list.h, self.scroll as f32 * ROW_H)
        {
            mdshared_ui::scroll::draw_scrollbar(p, &pal, track, thumb, false);
        }

        let picks = self.picks();
        let (note, color): (String, _) = match (&self.copy, &self.open_notice) {
            _ if self.moving.is_some() => (self.moving.clone().unwrap_or_default(), pal.text),
            (CopyState::Done(Err(error)), _) => ((*error).into(), pal.danger),
            (CopyState::Copying(_), _) => ("Copying to clipboard…".into(), pal.muted),
            (_, Some(Err(error))) => (error.clone(), pal.danger),
            (_, Some(Ok(message))) => ((*message).into(), pal.muted),
            _ if self.why.is_some() => (self.why.clone().unwrap_or_default(), pal.warn),
            _ if self.looking => ("Nothing is changed by looking.".into(), pal.muted),
            _ if !picks.is_empty() => {
                let size = picks.iter().map(|pick| pick.size).sum();
                (format!("{} ticked  ·  {}", picks.len(), size_text(size)), pal.text)
            }
            (CopyState::Done(Ok(())), None) => ("Copied to clipboard".into(), pal.muted),
            _ => (
                "Tick what can go, or a heading for all of it. Rows without a box are only reported; \
                 click one to see why."
                    .into(),
                pal.muted,
            ),
        };
        p.paragraph(Face::Ui, 12.0, x, list.bottom() + 8.0, width, &note, color);

        let label = if picks.is_empty() { "Remove…".to_owned() } else { format!("Remove {}…", picks.len()) };
        let mut disabled = Vec::new();
        if picks.is_empty() || !idle {
            disabled.push(REMOVE);
        }
        if !idle {
            disabled.push(AGAIN);
        }
        let buttons = [("Close", true, CANCEL), ("Look again", false, AGAIN), (label.as_str(), false, REMOVE)];
        d.footer_disabled(p, footer, &buttons, &disabled);
    }

    /// Asks once about `picks`, with their number, size and paths; the page waits behind the question.
    fn ask(self: Box<Self>, st: &mut AppState, picks: Vec<Pick>) {
        let size = size_text(picks.iter().map(|pick| pick.size).sum());
        let title = match picks.as_slice() {
            [one] => format!("Move “{}” ({size}) to the Recycle Bin?", one.title),
            _ => format!("Move {} items ({size}) to the Recycle Bin?", picks.len()),
        };
        let mut text = String::new();
        let groups = self.report.iter().flat_map(|report| &report.groups);
        for kind in groups.map(|group| group.kind) {
            let of: Vec<&Pick> = picks.iter().filter(|pick| pick.kind == kind).collect();
            if !of.is_empty() {
                let size = size_text(of.iter().map(|pick| pick.size).sum());
                text.push_str(&format!("{}, {size}:\n", Report::counted(kind, of.len())));
                for pick in of {
                    text.push_str(&format!("{}\n", hk::shown_path(pick.removal.path())));
                    if let Removal::Worktree { branch, commit, merged_into, ignored, .. } = &pick.removal {
                        text.push_str(&worktree_text(branch, commit, merged_into, ignored));
                    }
                }
                text.push('\n');
            }
        }
        let trees = picks.iter().filter(|pick| matches!(pick.removal, Removal::Worktree { .. })).count();
        if trees > 0 {
            let (them, folder, works) = if trees == 1 {
                ("the worktree", "the folder", "it works")
            } else {
                ("the worktrees", "a folder", "that worktree works")
            };
            text.push_str(&format!(
                "Git still lists {them} until `git worktree prune` runs, which Git's own cleanup can also do for \
                 one unused for three months. Restore {folder} before that and {works} again.\n\n"
            ));
        }
        if picks.iter().any(|pick| matches!(pick.removal, Removal::Build(_))) {
            text.push_str(
                "A build folder goes with everything in it, also a file someone put there by hand. \
                 Cargo makes only its own output again.\n\n",
            );
        }
        text.push_str(
            "Switch looks at each one again right before it moves, and leaves what it finds in use or changed. \
             It also leaves what the Recycle Bin has no room for, so that nothing older in there is lost. \
             The space is free once you empty the Recycle Bin.",
        );
        if st.source.is_demo() {
            text.push_str("\n\nDemo: nothing is removed.");
        }
        st.confirm_scroll = 0.0;
        let page = Arc::new(std::sync::Mutex::new(Some(self)));
        st.dialog = Some(Dialog::Confirm {
            title,
            text,
            ok: "Move to Recycle Bin".into(),
            then: Pending::Housekeeping(Asked { page, picks }),
        });
    }

    /// A press on the page, which stays open or gives way to its question.
    pub(crate) fn pressed(mut self: Box<Self>, st: &mut AppState, id: u32) {
        let idle = !self.looking && self.moving.is_none();
        let picks = match id {
            REMOVE if idle => self.picks(),
            id if (REMOVE_ROW..PICK_GROUP).contains(&id) && idle => {
                let removal = self.item((id - REMOVE_ROW) as usize).and_then(|item| item.removal.clone().ok());
                self.removable(None).into_iter().filter(|pick| Some(&pick.removal) == removal.as_ref()).collect()
            }
            _ => Vec::new(),
        };
        if !picks.is_empty() {
            self.ask(st, picks);
        } else if self.click(st, id) {
            st.dialog = Some(Dialog::Housekeeping(self));
        }
    }

    pub(crate) fn click(&mut self, st: &mut AppState, id: u32) -> bool {
        let idle = !self.looking && self.moving.is_none();
        match id {
            CANCEL => return false,
            id if (FILTER..FILTER + FILTERS.len() as u32).contains(&id) && idle => {
                self.set_filter(FILTERS[(id - FILTER) as usize].0);
            }
            id if (PICK_ROW..TOGGLE_GROUP).contains(&id) && idle => self.tick((id - PICK_ROW) as usize),
            id if (PICK_GROUP..PICK_ROW).contains(&id) && idle => {
                let at = (id - PICK_GROUP) as usize;
                self.tick_head(at);
            }
            AGAIN if idle => st.housekeeping_look(self),
            id if id >= COPY_ROW && !self.looking && !matches!(self.copy, CopyState::Copying(_)) => {
                if let Some(item) = self.item((id - COPY_ROW) as usize) {
                    let text = match &item.action {
                        ItemAction::CopyCommand(command) => Some(command.clone()),
                        ItemAction::CopyPath(path) => Some(path.display().to_string()),
                        ItemAction::Info => None,
                    };
                    if let (Some(text), Some(proxy)) = (text, st.proxy.clone()) {
                        self.open_notice = None;
                        let generation = self.generation;
                        let queued = st.queue_housekeeping_copy(ClipboardJob {
                            text,
                            complete: Box::new(move |result| {
                                if let Ok(proxy) = proxy.lock() {
                                    proxy.send(Msg::HousekeepingCopied { generation, result });
                                }
                            }),
                        });
                        self.copy =
                            if queued { CopyState::Copying(generation) } else { CopyState::Done(Err(COPY_FAILED)) };
                    }
                }
            }
            id if (OPEN_ROW..COPY_ROW).contains(&id) && !self.looking => {
                if let Some(folder) = self.item((id - OPEN_ROW) as usize).and_then(|item| item.open_folder.clone()) {
                    if st.source.is_demo() {
                        self.open_notice = Some(Ok("Demo: Explorer was not started"));
                    } else if let Err(e) = crate::run::open_folder(&folder) {
                        self.open_notice = Some(Err(format!("Could not open the folder: {e}")));
                    } else {
                        self.open_notice = None;
                    }
                }
            }
            id if (TOGGLE_GROUP..OPEN_ROW).contains(&id) && !self.looking => {
                if let Some(Line::Head { kind, .. }) = self.lines.get((id - TOGGLE_GROUP) as usize) {
                    self.toggle_group(*kind);
                }
            }
            _ => {}
        }
        true
    }

    /// Up and Down go from row to row, Space ticks, Left and Right close and open a group, Ctrl+A
    /// ticks everything shown and Delete asks about what is ticked.
    pub(crate) fn key(&mut self, st: &mut AppState, key: &KeyName, mods: Mods) -> bool {
        let idle = !self.looking && self.moving.is_none();
        match key {
            KeyName::Escape => return false,
            KeyName::Enter if !self.looking => return self.click(st, CANCEL),
            KeyName::Up => self.go(-1),
            KeyName::Down => self.go(1),
            KeyName::PageUp => self.go(-(self.rows_in_view as isize)),
            KeyName::PageDown => self.go(self.rows_in_view as isize),
            KeyName::Left | KeyName::Right => {
                if let Some(Line::Head { kind, expanded, .. }) = self.at.and_then(|at| self.lines.get(at))
                    && *expanded == matches!(key, KeyName::Left)
                {
                    self.toggle_group(*kind);
                }
            }
            KeyName::Space if idle => {
                if let Some(at) = self.at {
                    if matches!(self.lines.get(at), Some(Line::Head { .. })) {
                        self.tick_head(at);
                    } else {
                        self.tick(at);
                    }
                }
            }
            KeyName::Char(c) if mods.ctrl && c.eq_ignore_ascii_case(&'a') && idle => self.tick_all(None),
            _ => {}
        }
        true
    }

    fn go(&mut self, step: isize) {
        let Some(last) = self.lines.len().checked_sub(1) else { return };
        let at = self.at.map_or(self.scroll, |at| at.saturating_add_signed(step)).min(last);
        self.at = Some(at);
        self.why = None;
        self.scroll = self.scroll.min(at).max((at + 1).saturating_sub(self.rows_in_view));
    }

    fn scroll_by(&mut self, step: isize) {
        let max = self.lines.len().saturating_sub(self.rows_in_view);
        self.scroll = self.scroll.saturating_add_signed(step).min(max);
    }

    pub(crate) fn wheel(&mut self, dy: f32) {
        self.scroll_by(if dy > 0.0 { -3 } else { 3 });
    }
}

#[cfg(test)]
#[path = "housekeeping/tests.rs"]
mod tests;
