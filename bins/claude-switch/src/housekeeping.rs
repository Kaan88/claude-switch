//! "Housekeeping…": what is left behind, with sizes, removed on a click after the list was shown
//! (`claude_switch_core::housekeeping`, DESIGN.md "Housekeeping"): linked git worktrees of the
//! session folders' repositories, folders that once were worktrees, handover notes and
//! `marks.json` entries of sessions that are gone, and cargo's build output with each drive's
//! free space. Only verified marks can be removed. Scanning and saving marks run off the window thread.

use std::collections::HashSet;
use std::path::PathBuf;

use claude_switch_core::compact::{HandoverMarker, HandoverNote};
use claude_switch_core::housekeeping::{self as hk, Build, Drive, Found, Loose, Places, Worktree, size_text};
use claude_switch_core::marks::Marks;
use mdshared_ui::check::{TICK, Tick, draw_tick};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::source::Source;
use crate::state::{AppState, Msg, Target};

pub const COMMAND: u32 = 253;
pub const LABEL: &str = "Housekeeping…";
const BACK: u32 = 44;
const AGAIN: u32 = 45;
/// A listed line's row is `ROW` plus its place in the list.
const ROW: u32 = 1000;
const ROW_H: f32 = 62.0;
const COPY_ROW: u32 = 1 << 30;

/// What a background job sends the window.
pub enum Update {
    Found { generation: u64, found: Box<Found>, marks: Vec<String>, marks_total: usize, listed: Box<Marks> },
    Removed { generation: u64, result: Result<usize, String>, removed: Option<Box<(Marks, Vec<String>)>> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Looking,
    List,
    Confirm,
    Removing,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Listed,
    CopyPath,
    Marks,
}

#[derive(Clone, Debug)]
struct Item {
    what: What,
    title: String,
    detail: String,
    size: u64,
    /// Why it is only listed.
    kept: Option<String>,
}

#[derive(Clone, Debug)]
enum Line {
    Head {
        title: String,
        detail: String,
    },
    Item(Item),
    /// A plain line (a problem, a result).
    Note {
        text: String,
        error: bool,
    },
}

pub struct Housekeeping {
    phase: Phase,
    generation: u64,
    /// The `marks.json` sessions whose transcripts are gone, and how many entries it has.
    marks: Vec<String>,
    marks_when_listed: Marks,
    /// The list: headings and items.
    lines: Vec<Line>,
    /// The confirmation's lines, then the results'.
    other: Vec<Line>,
    picked: bool,
    highlight: Option<usize>,
    scroll: usize,
    rows_in_view: usize,
    result: Result<usize, String>,
}

fn name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn drives_text(drives: &[Drive]) -> String {
    drives
        .iter()
        .map(|d| format!("{} has {} free of {}", d.root.display(), size_text(d.free), size_text(d.total)))
        .collect::<Vec<_>>()
        .join("  ·  ")
}

impl AppState {
    pub fn ask_housekeeping(&mut self) {
        let mut d = Box::new(Housekeeping::new());
        self.housekeeping_look(&mut d);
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

    /// Looks, off the window's thread when there is one.
    fn housekeeping_look(&mut self, d: &mut Housekeeping) {
        self.housekeeping_gen = self.housekeeping_gen.wrapping_add(1);
        let generation = self.housekeeping_gen;
        d.generation = generation;
        d.phase = Phase::Looking;
        let update = match &self.source {
            Source::Real(roots) => {
                let roots = roots.clone();
                let config = self.config.clone();
                let known = self.housekeeping_known_ids();
                let places = Places {
                    folders: self
                        .sessions
                        .iter()
                        .map(|s| s.cwd.clone())
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect(),
                    busy: self.busy_folders(),
                    build_roots: self
                        .config
                        .build_folders
                        .iter()
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .collect(),
                    ..Places::default()
                };
                // Tests never look at this machine's own build output (`CARGO_TARGET_DIR`).
                #[cfg(not(test))]
                let places = places.with_environment(&roots.home);
                #[cfg(test)]
                let places = Places { home: Some(roots.home.clone()), ..places };
                self.housekeeping_run(generation, Phase::Looking, move || {
                    let mut found = hk::scan(&places, &roots, &config, &known);
                    let listed = match Marks::load(&roots) {
                        Ok(listed) => listed,
                        Err(e) => {
                            found.problems.push(format!("Could not read marks.json: {e}"));
                            Marks::default()
                        }
                    };
                    let marks = if found.transcripts_complete {
                        listed.stale(&|id| found.present.contains(id))
                    } else {
                        Vec::new()
                    };
                    Update::Found {
                        generation,
                        found: Box::new(found),
                        marks,
                        marks_total: listed.session_count(),
                        listed: Box::new(listed),
                    }
                })
            }
            Source::Demo => Some(Update::Found {
                generation,
                found: Box::new(demo()),
                marks: vec!["demo".into()],
                marks_total: 1,
                listed: Box::default(),
            }),
        };
        if let Some(update) = update {
            d.apply(update);
        }
    }

    /// Runs `job` off the window's thread, its answer coming as a message; without a window
    /// (tests), here, its answer returned.
    fn housekeeping_run(
        &self,
        generation: u64,
        phase: Phase,
        job: impl FnOnce() -> Update + Send + 'static,
    ) -> Option<Update> {
        let Some(proxy) = self.proxy.clone() else { return Some(job()) };
        std::thread::spawn(move || {
            let update = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or_else(|_| {
                if phase == Phase::Looking {
                    return Update::Found {
                        generation,
                        found: Box::new(Found {
                            problems: vec!["The scan stopped unexpectedly".into()],
                            ..Found::default()
                        }),
                        marks: Vec::new(),
                        marks_total: 0,
                        listed: Box::default(),
                    };
                }
                Update::Removed {
                    generation,
                    result: Err("the marks removal stopped unexpectedly".into()),
                    removed: None,
                }
            });
            if let Ok(proxy) = proxy.lock() {
                proxy.send(Msg::Housekeeping(Box::new(update)));
            }
        });
        None
    }

    /// A background job's answer, for the open page (or a notice when it is closed).
    pub fn housekeeping_update(&mut self, mut update: Update) {
        if let Update::Removed { removed, .. } = &mut update
            && let Some(saved) = removed.take()
        {
            let (listed, ids) = *saved;
            self.marks.adopt_housekeeping_removals(&listed, &ids);
        }
        if let Some(Dialog::Housekeeping(mut d)) = self.dialog.take_if(|d| matches!(d, Dialog::Housekeeping(_))) {
            let left = d.apply(update);
            self.dialog = Some(Dialog::Housekeeping(d));
            if let Some(Update::Removed { result, .. }) = left {
                self.housekeeping_notice(&result);
            }
        } else if let Update::Removed { result, .. } = update {
            self.housekeeping_notice(&result);
        }
    }

    /// How a removal went, when the page was closed before it ended.
    fn housekeeping_notice(&mut self, result: &Result<usize, String>) {
        let mut text = removed_text(result);
        if let Err(reason) = result {
            text.push_str(&format!(" {reason}"));
        }
        self.note("Housekeeping done", text);
    }

    /// Rechecks and saves the selected marks off the window thread.
    fn housekeeping_remove(&mut self, d: &mut Housekeeping) {
        d.phase = Phase::Removing;
        if self.source.is_demo() {
            d.done(Err("The demo removes nothing.".into()));
            return;
        }
        if self.marks_read_only {
            d.done(Err("marks.json is read-only in this window.".into()));
            return;
        }
        let Some(roots) = self.source.roots().cloned() else { return };
        let config = self.config.clone();
        let known = self.housekeeping_known_ids();
        let generation = d.generation;
        let stale_marks: Vec<_> =
            d.marks.iter().filter(|id| !self.marks.has_pending_session_edit(id)).cloned().collect();
        let marks_when_listed = d.marks_when_listed.clone();
        let job = move || {
            let (present, inputs) = match fresh_present(&roots, &config, &known) {
                Ok(discovery) => discovery,
                Err(why) => return Update::Removed { generation, result: Err(why), removed: None },
            };
            let ticket = crate::save_queue::submit(
                || {},
                move || {
                    let result =
                        Marks::save_forgetting_stale(&roots, &marks_when_listed, &stale_marks, &present, || {
                            inputs.verify()
                        });
                    result.map(|ids| (marks_when_listed, ids))
                },
            );
            let (result, removed) = match ticket.wait() {
                Some(Ok((_, ids))) if ids.is_empty() => {
                    (Err("The listed marks changed or their sessions are present.".into()), None)
                }
                Some(Ok((listed, ids))) => (Ok(ids.len()), Some(Box::new((listed, ids)))),
                Some(Err(e)) => (Err(e.to_string()), None),
                None => (Err("The marks writer stopped unexpectedly.".into()), None),
            };
            Update::Removed { generation, result, removed }
        };
        if let Some(mut update) = self.housekeeping_run(generation, Phase::Removing, job) {
            if let Update::Removed { removed, .. } = &mut update
                && let Some(saved) = removed.take()
            {
                let (listed, ids) = *saved;
                self.marks.adopt_housekeeping_removals(&listed, &ids);
            }
            d.apply(update);
        }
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

fn removed_text(result: &Result<usize, String>) -> String {
    let count = result.as_ref().copied().unwrap_or_default();
    let entries = if count == 1 { "entry" } else { "entries" };
    format!("{count} marks {entries} removed.")
}

fn fresh_present(
    roots: &claude_switch_core::Roots,
    config: &claude_switch_core::Config,
    known: &HashSet<String>,
) -> Result<(HashSet<String>, hk::PresenceInputs), String> {
    let mut inputs = hk::PresenceInputs::default();
    inputs.watch(&roots.config_file()).map_err(|e| e.to_string())?;
    let (mut current, damaged) = claude_switch_core::config::load_checked(roots);
    if damaged {
        return Err("could not verify the current account settings".into());
    }
    current.accounts.extend(config.accounts.iter().cloned());
    let mut present = inputs
        .transcript_ids(roots, &current, std::slice::from_ref(&config.import_folder))
        .map_err(|e| format!("could not verify transcripts: {e}"))?;
    inputs.watch_sessions(roots, &current).map_err(|e| format!("could not check running sessions: {e}"))?;
    let (running, gap) = claude_switch_core::running::scan_explained(roots, &current);
    if let Some(why) = gap {
        return Err(format!("could not check running sessions: {why}"));
    }
    present.extend(running.into_iter().map(|r| r.session_id.to_ascii_lowercase()));
    present.extend(known.iter().cloned());
    Ok((present, inputs))
}

impl Housekeeping {
    fn new() -> Self {
        Self {
            phase: Phase::Looking,
            generation: 0,
            marks: Vec::new(),
            marks_when_listed: Marks::default(),
            lines: Vec::new(),
            other: Vec::new(),
            picked: false,
            highlight: None,
            scroll: 0,
            rows_in_view: 8,
            result: Ok(0),
        }
    }

    /// Takes a job's answer when it is the one this page waits for; drops stale scans; otherwise
    /// gives it back.
    fn apply(&mut self, update: Update) -> Option<Update> {
        match update {
            Update::Found { generation, found, marks, marks_total, listed }
                if self.phase == Phase::Looking && generation == self.generation =>
            {
                self.marks_when_listed = *listed;
                self.show(*found, marks, marks_total);
                None
            }
            Update::Found { .. } => None,
            Update::Removed { generation, result, .. }
                if self.phase == Phase::Removing && generation == self.generation =>
            {
                self.done(result);
                None
            }
            other => Some(other),
        }
    }

    fn show(&mut self, found: Found, marks: Vec<String>, total: usize) {
        self.lines = list_lines(&found, &marks, total);
        self.marks = marks;
        self.picked = false;
        self.highlight = None;
        self.scroll = 0;
        self.phase = Phase::List;
    }

    fn done(&mut self, result: Result<usize, String>) {
        self.phase = Phase::Done;
        self.scroll = 0;
        self.highlight = None;
        self.other.clear();
        if let Err(reason) = &result {
            self.other.push(Line::Note { text: reason.clone(), error: true });
        }
        self.result = result;
    }

    fn item(&self, at: usize) -> Option<&Item> {
        match self.lines.get(at) {
            Some(Line::Item(item)) => Some(item),
            _ => None,
        }
    }

    fn removable(&self, at: usize) -> bool {
        self.item(at).is_some_and(|i| i.what == What::Marks)
    }

    fn toggle(&mut self, at: usize) {
        if self.removable(at) {
            self.picked = !self.picked;
        }
        if self.item(at).is_some() {
            self.highlight = Some(at);
        }
    }

    /// The confirmation: each ticked item and what happens to it.
    fn confirm(&mut self) {
        let count = self.marks.len();
        let entries = if count == 1 { "entry" } else { "entries" };
        self.other = vec![Line::Head {
            title: format!("Remove {count} marks {entries}?"),
            detail: "Each entry is checked again before marks.json is saved.".into(),
        }];
        self.scroll = 0;
        self.phase = Phase::Confirm;
    }
}

/// A heading with its items, or what says there is none.
fn section(lines: &mut Vec<Line>, title: &str, items: Vec<Item>, none: &str, extra: Option<String>) {
    let size: u64 = items.iter().map(|i| i.size).sum();
    let mut detail = match items.len() {
        0 => none.to_owned(),
        n if size > 0 => format!("{n}  ·  {}", size_text(size)),
        n => n.to_string(),
    };
    if let Some(extra) = extra.filter(|e| !e.is_empty()) {
        detail = format!("{detail}  ·  {extra}");
    }
    lines.push(Line::Head { title: title.into(), detail });
    lines.extend(items.into_iter().map(Line::Item));
}

fn shell_path(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        format!("'{}'", path.replace('\'', "''"))
    } else {
        format!("'{}'", path.replace('\'', "'\"'\"'"))
    }
}

fn worktree_item(w: &Worktree) -> Item {
    let branch = w.branch.as_deref().map_or_else(|| "detached".to_owned(), |b| format!("branch {b}"));
    let mut state = Vec::new();
    if w.gone {
        state.push("folder gone, git still lists it".to_owned());
    }
    if w.error.is_none() {
        let base = w.base.as_deref().unwrap_or("the main branch");
        state.push(if w.merged { format!("merged into {base}") } else { format!("not merged into {base}") });
        state.push(match w.unpushed {
            0 => "pushed".to_owned(),
            1 => "1 commit on no remote".to_owned(),
            n => format!("{n} commits on no remote"),
        });
    }
    if w.changes > 0 {
        state.push(format!("{} {}", w.changes, if w.gone { "staged" } else { "uncommitted" }));
    }
    if w.ignored > 0 {
        state.push(format!("{} ignored", w.ignored));
    }
    state.extend(w.kept());
    state.push(w.path.display().to_string());
    let command = if w.gone {
        format!("git -C {} worktree prune --dry-run --verbose --expire now", shell_path(&w.repo))
    } else {
        format!("git -C {} worktree remove -- {}", shell_path(&w.repo), shell_path(&w.path))
    };
    Item {
        what: What::Listed,
        title: format!("{}  ·  {branch}  ·  {}", name(&w.path), name(&w.repo)),
        detail: state.join("  ·  "),
        size: w.size,
        kept: Some(command),
    }
}

fn loose_item(l: &Loose) -> Item {
    let of = l
        .repo
        .as_deref()
        .map_or_else(|| "its repository is gone".to_owned(), |r| format!("was a worktree of {}", name(r)));
    Item {
        what: What::Listed,
        title: name(&l.path),
        detail: format!(
            "{of}  ·  {}{}",
            l.error.as_deref().unwrap_or("only the old Git marker remains"),
            if l.busy { "  ·  in use" } else { "" }
        ),
        size: l.size,
        kept: Some(format!(
            "{} {}",
            if cfg!(windows) {
                "explorer.exe"
            } else if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            },
            shell_path(&l.path)
        )),
    }
}

fn build_item(b: &Build) -> Item {
    Item {
        what: What::CopyPath,
        title: b.path.display().to_string(),
        detail: format!("On {}", b.drive.display()),
        size: b.size,
        kept: Some("Review the folder before running cargo clean in its workspace".into()),
    }
}

fn note_item(note: &HandoverNote) -> Item {
    let status = match note.marker {
        HandoverMarker::Unopened => "Marked unopened",
        HandoverMarker::Absent => "No unopened marker · delivery unconfirmed",
        HandoverMarker::Unreadable => "Unopened marker could not be checked",
    };
    Item {
        what: What::CopyPath,
        title: note.path.display().to_string(),
        detail: status.into(),
        size: note.size,
        kept: Some("Saved handover note".into()),
    }
}

fn list_lines(found: &Found, marks: &[String], total: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let worktrees = found.worktrees.iter().map(worktree_item).collect();
    section(&mut lines, "Git worktrees", worktrees, "None besides the session folders' repositories", None);
    let loose = found.loose.iter().map(loose_item).collect();
    section(&mut lines, "Folders that once were worktrees", loose, "None", None);
    let notes = found.notes.iter().map(note_item).collect();
    section(&mut lines, "Handover notes", notes, "No saved notes", None);
    let marks = if marks.is_empty() {
        Vec::new()
    } else {
        vec![Item {
            what: What::Marks,
            title: format!("{} of {total} entries name sessions whose transcripts are gone", marks.len()),
            detail: "marks.json: their names, pins, topics and handover links".into(),
            size: 0,
            kept: None,
        }]
    };
    let no_marks = if found.transcripts_complete { "No verified stale marks" } else { "Transcript check incomplete" };
    section(&mut lines, "Session marks", marks, no_marks, None);
    let builds = found.builds.iter().map(build_item).collect();
    section(&mut lines, "Build output", builds, "None found", Some(drives_text(&found.drives)));
    if found.builds.is_empty() {
        let text = "Name the folders cargo builds into in Settings › Sessions, Build folders.".into();
        lines.push(Line::Note { text, error: false });
    }
    lines.extend(found.problems.iter().map(|p| Line::Note { text: p.clone(), error: true }));
    lines
}

/// What `--demo` shows: made up, nothing on this computer.
fn demo() -> Found {
    let p =
        |s: &str| PathBuf::from(if cfg!(windows) { format!(r"C:\Users\demo\{s}") } else { format!("/home/demo/{s}") });
    let drive = PathBuf::from(if cfg!(windows) { r"D:\" } else { "/" });
    let tree = |path: &str, branch: &str, merged: bool, changes: usize, unpushed: usize, size: u64| Worktree {
        repo: p("src/tiles"),
        path: p(path),
        branch: Some(branch.into()),
        head: String::new(),
        base: Some("main".into()),
        merged,
        changes,
        ignored: 0,
        unpushed,
        locked: false,
        gone: false,
        size,
        busy: false,
        error: None,
    };
    let build = Build { path: drive.join("cargo-build").join("tiles"), drive: drive.clone(), size: 14_800_000_000 };
    Found {
        worktrees: vec![
            tree("src/tiles/.claude/worktrees/cache", "cache", true, 0, 0, 2_400_000_000),
            tree("src/tiles-eviction", "eviction", false, 2, 3, 310_000_000),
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
        ..Found::default()
    }
}

impl Housekeeping {
    /// The lines the phase shows.
    fn shown(&self) -> &[Line] {
        match self.phase {
            Phase::List => &self.lines,
            Phase::Confirm | Phase::Done => &self.other,
            Phase::Looking | Phase::Removing => &[],
        }
    }

    pub(crate) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let pal = d.pal;
        let fixed = 118.0 + DIALOG_FOOTER;
        let rows = (((h - 48.0 - fixed) / ROW_H).floor() as usize).clamp(3, 11);
        self.rows_in_view = rows;
        let card = dialog_card(720.0, fixed + rows as f32 * ROW_H, w, h);
        let footer = d.card(p, card);
        let title = match self.phase {
            Phase::Confirm => "Housekeeping: remove these?",
            Phase::Done => "Housekeeping: done",
            _ => "Housekeeping",
        };
        d.title(p, card, title);
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;
        let status = match self.phase {
            Phase::Looking => "Looking at worktrees, notes, marks and build output…".to_owned(),
            Phase::Removing => "Removing…".to_owned(),
            Phase::List => "Select stale marks to remove.".to_owned(),
            Phase::Confirm => "Remove saves the verified changes to marks.json.".to_owned(),
            Phase::Done => removed_text(&self.result),
        };
        p.text(Face::Ui, 12.0, x, card.y + 62.0, &status, pal.muted, width);
        let list = Rect::new(x, card.y + 80.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let max_scroll = self.shown().len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        let listing = self.phase == Phase::List;
        let lines: Vec<(usize, Line)> = self.shown().iter().cloned().enumerate().skip(self.scroll).take(rows).collect();
        for (k, line) in lines {
            let r = Rect::new(list.x, list.y + (k - self.scroll) as f32 * ROW_H, list.w, ROW_H);
            match line {
                Line::Head { title, detail } => {
                    p.text(Face::Semibold, 13.0, r.x + 12.0, r.y + 18.0, &title, pal.text, r.w - 24.0);
                    p.text(Face::Ui, 12.0, r.x + 12.0, r.y + 35.0, &detail, pal.muted, r.w - 24.0);
                }
                Line::Note { text, error } => {
                    let colour = if error { pal.danger } else { pal.muted };
                    p.text(Face::Ui, 12.0, r.x + 12.0, r.cy(), &text, colour, r.w - 24.0);
                }
                Line::Item(item) if listing => {
                    let hot = d.hover == Some(Target::Dialog(ROW + k as u32));
                    if self.removable(k) && (hot || self.highlight == Some(k)) {
                        p.rbox(r.inset(2.0), 4.0, pal.selection);
                    }
                    let tx = r.x + 20.0 + TICK;
                    let size = if item.size > 0 { size_text(item.size) } else { String::new() };
                    let sw = if size.is_empty() { 0.0 } else { p.measure(Face::Ui, 12.0, &size) + 12.0 };
                    let tw = r.right() - 12.0 - sw - tx;
                    if self.removable(k) {
                        let tick = Tick::new(self.picked);
                        let tick = if self.highlight == Some(k) { tick.with_focus() } else { tick };
                        draw_tick(p, &pal, Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
                        d.hits.push((r, Target::Dialog(ROW + k as u32)));
                    }
                    p.text(Face::Ui, 13.0, tx, r.y + 17.0, &item.title, pal.text, tw);
                    if !size.is_empty() {
                        p.text_right(Face::Ui, 12.0, r.right() - 12.0, r.y + 17.0, &size, pal.muted);
                    }
                    p.text(Face::Ui, 12.0, tx, r.y + 35.0, &item.detail, pal.muted, r.right() - 12.0 - tx);
                    if let Some(why) = &item.kept {
                        let text = format!("Only listed: {why}");
                        let copy = matches!(item.what, What::Listed | What::CopyPath);
                        let space = if copy { 112.0 } else { 12.0 };
                        p.text(Face::Ui, 12.0, tx, r.y + 52.0, &text, pal.warn, r.right() - space - tx);
                        if copy {
                            let button = Rect::new(r.right() - 108.0, r.y + 39.0, 100.0, 22.0);
                            let target = Target::Dialog(COPY_ROW + k as u32);
                            if d.hover == Some(target) {
                                p.rbox(button, 4.0, pal.selection);
                            }
                            p.text(
                                Face::Ui,
                                12.0,
                                button.x + 9.0,
                                button.cy(),
                                if item.what == What::CopyPath { "Copy path" } else { "Copy command" },
                                pal.text,
                                button.w - 12.0,
                            );
                            d.hits.push((button, target));
                        }
                    }
                }
                Line::Item(_) => {}
            }
        }
        p.restore(clip);
        match self.phase {
            Phase::Looking | Phase::Removing => d.footer(p, footer, &[("Close", false, CANCEL)]),
            Phase::List => {
                let disabled: &[u32] = if !self.picked { &[OK] } else { &[] };
                let buttons = [("Remove…", true, OK), ("Look again", false, AGAIN), ("Close", false, CANCEL)];
                d.footer_disabled(p, footer, &buttons, disabled);
            }
            // Remove is not the default: Enter goes back.
            Phase::Confirm => d.footer(p, footer, &[("Back", true, BACK), ("Remove", false, OK)]),
            Phase::Done => d.footer(p, footer, &[("Close", true, CANCEL), ("Look again", false, AGAIN)]),
        }
    }

    /// A click on `id`. False when the dialog closes.
    pub(crate) fn click(&mut self, st: &mut AppState, id: u32) -> bool {
        match (self.phase, id) {
            (_, CANCEL) => return false,
            (Phase::List | Phase::Done, AGAIN) => st.housekeeping_look(self),
            (Phase::List, OK) if self.picked => self.confirm(),
            (Phase::List, id) if id >= COPY_ROW => {
                if let Some(item) = self.item((id - COPY_ROW) as usize) {
                    match item.what {
                        What::Listed => {
                            if let Some(command) = &item.kept {
                                mdshared_ui::platform::set_clipboard_text(command);
                            }
                        }
                        What::CopyPath => {
                            mdshared_ui::platform::set_clipboard_text(&item.title);
                        }
                        What::Marks => {}
                    }
                }
            }
            (Phase::List, id) if id >= ROW => self.toggle((id - ROW) as usize),
            (Phase::Confirm, BACK) => {
                self.phase = Phase::List;
                self.scroll = 0;
            }
            (Phase::Confirm, OK) => st.housekeeping_remove(self),
            _ => {}
        }
        true
    }

    /// True when the key was used up; Escape goes to the common route (it closes).
    pub(crate) fn key(&mut self, st: &mut AppState, key: &KeyName) -> bool {
        match key {
            KeyName::Escape => return false,
            KeyName::Enter => {
                let id = match self.phase {
                    Phase::List if self.picked => OK,
                    Phase::List => return true,
                    Phase::Confirm => BACK,
                    Phase::Done => CANCEL,
                    Phase::Looking | Phase::Removing => return true,
                };
                return self.click(st, id);
            }
            KeyName::Space if self.phase == Phase::List => {
                if let Some(at) = self.highlight {
                    self.toggle(at);
                }
            }
            KeyName::Up | KeyName::Down if self.phase == Phase::List => {
                let down = *key == KeyName::Down;
                let from = self.highlight;
                let next = (0..self.lines.len())
                    .filter(|&at| self.removable(at))
                    .filter(|&at| match from {
                        None => true,
                        Some(f) if down => at > f,
                        Some(f) => at < f,
                    })
                    .reduce(|a, b| if down { a.min(b) } else { a.max(b) });
                if let Some(at) = next {
                    self.highlight = Some(at);
                    self.reveal(at);
                }
            }
            KeyName::Up | KeyName::Down | KeyName::PageUp | KeyName::PageDown => {
                let step = if matches!(key, KeyName::Up | KeyName::PageUp) { -3 } else { 3 };
                self.scroll_by(step);
            }
            _ => {}
        }
        true
    }

    fn reveal(&mut self, at: usize) {
        if at < self.scroll {
            // Its heading too, when it is just above.
            self.scroll = at.saturating_sub(1);
        } else if at >= self.scroll + self.rows_in_view {
            self.scroll = at + 1 - self.rows_in_view;
        }
    }

    fn scroll_by(&mut self, step: isize) {
        let max = self.shown().len().saturating_sub(self.rows_in_view);
        self.scroll = self.scroll.saturating_add_signed(step).min(max);
    }

    pub(crate) fn wheel(&mut self, dy: f32) {
        self.scroll_by(if dy > 0.0 { -3 } else { 3 });
    }
}

#[cfg(test)]
#[path = "housekeeping/tests.rs"]
mod tests;
