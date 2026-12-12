//! "Housekeeping…": what is left behind, with sizes, removed on a click after the list was shown
//! (`claude_switch_core::housekeeping`, DESIGN.md "Housekeeping"): linked git worktrees of the
//! session folders' repositories, folders that once were worktrees, handover notes and
//! `marks.json` entries of sessions that are gone, and cargo's build output with each drive's
//! free space. A worktree with work in it is only listed. Looking and removing run off the
//! window's thread; the marks are the window's own and are forgotten on it.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use claude_switch_core::compact::LeftNote;
use claude_switch_core::housekeeping::{self as hk, Build, Drive, Found, Loose, Places, Worktree, size_text};
use mdshared_ui::check::{TICK, Tick, draw_tick};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::source::Source;
use crate::state::{AppState, Msg, Target};

pub const COMMAND: u32 = 251;
pub const LABEL: &str = "Housekeeping…";
const BACK: u32 = 44;
const AGAIN: u32 = 45;
/// A listed line's row is `ROW` plus its place in the list.
const ROW: u32 = 1000;
const ROW_H: f32 = 46.0;

/// What a background job sends the window.
pub enum Update {
    Found(Box<Found>),
    Removed(Vec<Outcome>),
}

/// How one removal went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub what: String,
    pub size: u64,
    pub result: Result<(), String>,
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
    Worktree(usize),
    Loose(usize),
    Build(usize),
    Notes,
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
    found: Found,
    /// The `marks.json` sessions whose transcripts are gone, and how many entries it has.
    marks: Vec<String>,
    marks_total: usize,
    /// The list: headings and items.
    lines: Vec<Line>,
    /// The confirmation's lines, then the results'.
    other: Vec<Line>,
    picked: BTreeSet<usize>,
    highlight: Option<usize>,
    scroll: usize,
    rows_in_view: usize,
    outcomes: Vec<Outcome>,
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

    /// The folders that a running session or an open tab works in.
    fn busy_folders(&self) -> Vec<PathBuf> {
        let tabs = self.tabs.list.iter().flat_map(|t| [t.cwd.clone(), t.folder.clone()]).flatten();
        self.running.iter().map(|r| r.cwd.clone()).chain(tabs).filter(|p| !p.as_os_str().is_empty()).collect()
    }

    /// Looks, off the window's thread when there is one.
    fn housekeeping_look(&mut self, d: &mut Housekeeping) {
        d.phase = Phase::Looking;
        d.outcomes.clear();
        let update = match &self.source {
            Source::Real(roots) => {
                let roots = roots.clone();
                let config = self.config.clone();
                let known: HashSet<String> = self.by_id.keys().cloned().collect();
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
                self.housekeeping_run(move || Update::Found(Box::new(hk::scan(&places, &roots, &config, &known))))
            }
            Source::Demo => Some(Update::Found(Box::new(demo()))),
        };
        if let Some(update) = update {
            d.apply(self, update);
        }
    }

    /// Runs `job` off the window's thread, its answer coming as a message; without a window
    /// (tests), here, its answer returned.
    fn housekeeping_run(&mut self, job: impl FnOnce() -> Update + Send + 'static) -> Option<Update> {
        let Some(proxy) = self.proxy.clone() else { return Some(job()) };
        std::thread::spawn(move || {
            let update = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or_else(|_| {
                Update::Removed(vec![Outcome {
                    what: "Housekeeping".into(),
                    size: 0,
                    result: Err("it stopped unexpectedly".into()),
                }])
            });
            if let Ok(proxy) = proxy.lock() {
                proxy.send(Msg::Housekeeping(Box::new(update)));
            }
        });
        None
    }

    /// A background job's answer, for the open page (or a notice when it is closed).
    pub fn housekeeping_update(&mut self, update: Update) {
        if let Some(Dialog::Housekeeping(mut d)) = self.dialog.take_if(|d| matches!(d, Dialog::Housekeeping(_))) {
            let left = d.apply(self, update);
            self.dialog = Some(Dialog::Housekeeping(d));
            if let Some(Update::Removed(outcomes)) = left {
                self.housekeeping_notice(&outcomes);
            }
        } else if let Update::Removed(outcomes) = update {
            self.housekeeping_notice(&outcomes);
        }
    }

    /// How a removal went, when the page was closed before it ended.
    fn housekeeping_notice(&mut self, outcomes: &[Outcome]) {
        let kept = outcomes.iter().filter(|o| o.result.is_err()).count();
        let freed: u64 = outcomes.iter().filter(|o| o.result.is_ok()).map(|o| o.size).sum();
        let why = if kept > 0 { format!("; {kept} kept (Housekeeping… lists them again)") } else { String::new() };
        let text = format!("{} removed, {} freed{why}.", outcomes.len() - kept, size_text(freed));
        self.note("Housekeeping done", text);
    }

    /// Removes what is ticked: the marks here, the rest off the window's thread.
    fn housekeeping_remove(&mut self, d: &mut Housekeeping) {
        let picked: Vec<What> = d.picked_items().map(|i| i.what).collect();
        d.phase = Phase::Removing;
        d.outcomes.clear();
        if self.source.is_demo() {
            d.outcomes.push(Outcome {
                what: "Nothing".into(),
                size: 0,
                result: Err("the demo removes nothing".into()),
            });
            d.done();
            return;
        }
        let Some(roots) = self.source.roots().cloned() else { return };
        let present: HashSet<String> =
            d.found.present.iter().cloned().chain(self.by_id.keys().map(|k| k.to_ascii_lowercase())).collect();
        if picked.contains(&What::Marks) {
            let what = "Marks of sessions that are gone".to_owned();
            self.drain_marks();
            let result = if self.marks_read_only {
                Err("marks.json is read-only in this window".into())
            } else {
                let n = self.marks.forget_stale(&d.marks, &|id| present.contains(id));
                match self.marks.save(&roots) {
                    Ok(()) => {
                        d.outcomes.push(Outcome {
                            what: format!("{what} ({n} of {})", d.marks.len()),
                            size: 0,
                            result: Ok(()),
                        });
                        Ok(())
                    }
                    Err(e) => Err(e.to_string()),
                }
            };
            if let Err(e) = result {
                d.outcomes.push(Outcome { what, size: 0, result: Err(e) });
            }
        }
        let busy = self.busy_folders();
        let bin = self.recycle.clone();
        let found = d.found.clone();
        let job = move || {
            let mut out = Vec::new();
            for what in picked {
                match what {
                    What::Worktree(i) => {
                        let w = &found.worktrees[i];
                        let r = hk::remove_worktree(w, &busy);
                        out.push(Outcome { what: format!("Worktree {}", w.path.display()), size: w.size, result: r });
                    }
                    What::Loose(i) => {
                        let l = &found.loose[i];
                        let r = hk::remove_loose(l, &busy, bin.as_ref());
                        out.push(Outcome { what: format!("Folder {}", l.path.display()), size: l.size, result: r });
                    }
                    What::Build(i) => {
                        let b = &found.builds[i];
                        let r = hk::remove_build(b, &busy);
                        out.push(Outcome {
                            what: format!("Build output {}", b.path.display()),
                            size: b.size,
                            result: r,
                        });
                    }
                    What::Notes => {
                        let (mut n, mut size, mut errors) = (0, 0, Vec::new());
                        for note in &found.notes {
                            match claude_switch_core::compact::remove_left_note(&roots, &note.path, &|id| {
                                present.contains(id)
                            }) {
                                Ok(()) => (n, size) = (n + 1, size + note.size),
                                Err(e) => errors.push(format!("{}: {e}", name(&note.path))),
                            }
                        }
                        let what = format!("Handover notes ({n} of {})", found.notes.len());
                        let result = if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) };
                        out.push(Outcome { what, size, result });
                    }
                    What::Marks => {}
                }
            }
            Update::Removed(out)
        };
        if let Some(update) = self.housekeeping_run(job) {
            d.apply(self, update);
        }
    }
}

impl Housekeeping {
    fn new() -> Self {
        Self {
            phase: Phase::Looking,
            found: Found::default(),
            marks: Vec::new(),
            marks_total: 0,
            lines: Vec::new(),
            other: Vec::new(),
            picked: BTreeSet::new(),
            highlight: None,
            scroll: 0,
            rows_in_view: 8,
            outcomes: Vec::new(),
        }
    }

    /// Takes a job's answer when it is the one this page waits for; otherwise gives it back.
    fn apply(&mut self, st: &AppState, update: Update) -> Option<Update> {
        match update {
            Update::Found(found) if self.phase == Phase::Looking => {
                let marks = st.marks.stale(&|id| found.present.contains(id) || st.by_id.contains_key(id));
                self.show(*found, marks, st.marks.session_count());
                None
            }
            Update::Removed(outcomes) if self.phase == Phase::Removing => {
                self.outcomes.extend(outcomes);
                self.done();
                None
            }
            other => Some(other),
        }
    }

    fn show(&mut self, found: Found, marks: Vec<String>, total: usize) {
        self.found = found;
        self.marks = marks;
        self.marks_total = total;
        self.lines = list_lines(&self.found, &self.marks, self.marks_total);
        self.picked.clear();
        self.highlight = None;
        self.scroll = 0;
        self.phase = Phase::List;
    }

    fn done(&mut self) {
        self.phase = Phase::Done;
        self.scroll = 0;
        self.highlight = None;
        self.other = self
            .outcomes
            .iter()
            .map(|o| match &o.result {
                Ok(()) if o.size > 0 => {
                    Line::Note { text: format!("Removed  {}  ·  {}", o.what, size_text(o.size)), error: false }
                }
                Ok(()) => Line::Note { text: format!("Removed  {}", o.what), error: false },
                Err(e) => Line::Note { text: format!("Kept  {}: {e}", o.what), error: true },
            })
            .collect();
    }

    fn item(&self, at: usize) -> Option<&Item> {
        match self.lines.get(at) {
            Some(Line::Item(item)) => Some(item),
            _ => None,
        }
    }

    fn removable(&self, at: usize) -> bool {
        self.item(at).is_some_and(|i| i.kept.is_none())
    }

    fn picked_items(&self) -> impl Iterator<Item = &Item> {
        self.picked.iter().filter_map(|&at| self.item(at))
    }

    fn toggle(&mut self, at: usize) {
        if self.removable(at) && !self.picked.remove(&at) {
            self.picked.insert(at);
        }
        if self.item(at).is_some() {
            self.highlight = Some(at);
        }
    }

    /// The confirmation: each ticked item and what happens to it.
    fn confirm(&mut self) {
        let mut lines = vec![Line::Head {
            title: "Nothing else is touched.".into(),
            detail: "Worktrees go through git; other folders as said; branches and transcripts stay.".into(),
        }];
        for item in self.picked_items() {
            let how = match item.what {
                What::Worktree(i) if self.found.worktrees[i].gone => "git forgets it (its folder is gone already)",
                What::Worktree(_) => "git worktree remove; its branch stays",
                What::Loose(_) => "to the Recycle Bin",
                What::Build(_) => "deleted for good; cargo builds it again",
                What::Notes => "deleted for good",
                What::Marks => "removed from marks.json",
            };
            let size = if item.size > 0 { format!("  ·  {}", size_text(item.size)) } else { String::new() };
            lines.push(Line::Note { text: format!("{}  —  {how}{size}", item.title), error: false });
        }
        self.other = lines;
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

fn worktree_item(i: usize, w: &Worktree) -> Item {
    let branch = w.branch.as_deref().map_or_else(|| "detached".to_owned(), |b| format!("branch {b}"));
    let mut state = Vec::new();
    if w.gone {
        state.push("folder gone, git still lists it".to_owned());
    } else if w.error.is_none() {
        let base = w.base.as_deref().unwrap_or("the main branch");
        state.push(if w.merged { format!("merged into {base}") } else { format!("not merged into {base}") });
        state.push(match w.unpushed {
            0 => "pushed".to_owned(),
            1 => "1 commit on no remote".to_owned(),
            n => format!("{n} commits on no remote"),
        });
        if w.changes > 0 {
            state.push(format!("{} uncommitted", w.changes));
        }
    }
    state.push(w.path.display().to_string());
    Item {
        what: What::Worktree(i),
        title: format!("{}  ·  {branch}  ·  {}", name(&w.path), name(&w.repo)),
        detail: state.join("  ·  "),
        size: w.size,
        kept: w.kept(),
    }
}

fn loose_item(i: usize, l: &Loose) -> Item {
    let of = l
        .repo
        .as_deref()
        .map_or_else(|| "its repository is gone".to_owned(), |r| format!("was a worktree of {}", name(r)));
    Item {
        what: What::Loose(i),
        title: name(&l.path),
        detail: format!("{of}  ·  {}", l.path.display()),
        size: l.size,
        kept: l.busy.then(|| "A running session or an open tab works in it".into()),
    }
}

fn build_item(i: usize, b: &Build) -> Item {
    let of = b.project.as_deref().map_or_else(|| "in a build folder".to_owned(), |p| format!("output of {}", name(p)));
    Item {
        what: What::Build(i),
        title: b.path.display().to_string(),
        detail: format!("{of}  ·  on {}", b.drive.display()),
        size: b.size,
        kept: b.busy.then(|| "A running session or an open tab works in its project".into()),
    }
}

fn notes_item(notes: &[LeftNote]) -> Item {
    let sessions: HashSet<&str> = notes.iter().map(|n| n.session.as_str()).collect();
    let folder = notes.first().and_then(|n| n.path.parent()).map(|p| p.display().to_string()).unwrap_or_default();
    Item {
        what: What::Notes,
        title: format!("{} of {} sessions that are gone", plural(notes.len(), "note"), sessions.len()),
        detail: folder,
        size: notes.iter().map(|n| n.size).sum(),
        kept: None,
    }
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

fn list_lines(found: &Found, marks: &[String], total: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let worktrees = found.worktrees.iter().enumerate().map(|(i, w)| worktree_item(i, w)).collect();
    section(&mut lines, "Git worktrees", worktrees, "None besides the session folders' repositories", None);
    let loose = found.loose.iter().enumerate().map(|(i, l)| loose_item(i, l)).collect();
    section(&mut lines, "Folders that once were worktrees", loose, "None", None);
    let notes = if found.notes.is_empty() { Vec::new() } else { vec![notes_item(&found.notes)] };
    section(&mut lines, "Handover notes", notes, "None of sessions that are gone", None);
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
    section(&mut lines, "Session marks", marks, &format!("All {total} entries name sessions that are there"), None);
    let builds = found.builds.iter().enumerate().map(|(i, b)| build_item(i, b)).collect();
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
        base: Some("main".into()),
        merged,
        changes,
        unpushed,
        locked: false,
        gone: false,
        size,
        busy: false,
        error: None,
    };
    Found {
        worktrees: vec![
            tree("src/tiles/.claude/worktrees/cache", "cache", true, 0, 0, 2_400_000_000),
            tree("src/tiles-eviction", "eviction", false, 2, 3, 310_000_000),
        ],
        loose: vec![Loose { path: p("src/tiles-old"), repo: Some(p("src/tiles")), size: 1_100_000_000, busy: false }],
        builds: vec![Build {
            path: drive.join("cargo-build").join("tiles"),
            project: None,
            size: 14_800_000_000,
            drive: drive.clone(),
            busy: false,
        }],
        drives: vec![Drive { root: drive, free: 61_000_000_000, total: 512_000_000_000 }],
        notes: (0..3)
            .map(|k| LeftNote {
                path: p(&format!("AppData/Roaming/claude-switch/handover/{k}0000000-note.md")),
                session: format!("{k}0000000"),
                size: 9_000,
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
            Phase::List => {
                let size: u64 = self.picked_items().map(|i| i.size).sum();
                let ticked = self.picked.len();
                let size = if size > 0 { format!("  ·  {}", size_text(size)) } else { String::new() };
                format!("Tick what to remove; nothing goes before you confirm.  {ticked} ticked{size}")
            }
            Phase::Confirm => "Removed only after you press Remove; each is checked again first.".to_owned(),
            Phase::Done => {
                let freed: u64 = self.outcomes.iter().filter(|o| o.result.is_ok()).map(|o| o.size).sum();
                format!("{} freed", size_text(freed))
            }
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
                    if item.kept.is_none() && (hot || self.highlight == Some(k)) {
                        p.rbox(r.inset(2.0), 4.0, pal.selection);
                    }
                    let tx = r.x + 20.0 + TICK;
                    let size = if item.size > 0 { size_text(item.size) } else { String::new() };
                    let sw = if size.is_empty() { 0.0 } else { p.measure(Face::Ui, 12.0, &size) + 12.0 };
                    let tw = r.right() - 12.0 - sw - tx;
                    if item.kept.is_none() {
                        let tick = Tick::new(self.picked.contains(&k));
                        let tick = if self.highlight == Some(k) { tick.with_focus() } else { tick };
                        draw_tick(p, &pal, Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
                        d.hits.push((r, Target::Dialog(ROW + k as u32)));
                    }
                    p.text(Face::Ui, 13.0, tx, r.y + 17.0, &item.title, pal.text, tw);
                    if !size.is_empty() {
                        p.text_right(Face::Ui, 12.0, r.right() - 12.0, r.y + 17.0, &size, pal.muted);
                    }
                    match &item.kept {
                        Some(why) => {
                            let text = format!("Only listed: {why}");
                            p.text(Face::Ui, 12.0, tx, r.y + 35.0, &text, pal.warn, r.right() - 12.0 - tx);
                        }
                        None => {
                            _ = p.text(Face::Ui, 12.0, tx, r.y + 35.0, &item.detail, pal.muted, r.right() - 12.0 - tx)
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
                let disabled: &[u32] = if self.picked.is_empty() { &[OK] } else { &[] };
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
            (Phase::List, OK) if !self.picked.is_empty() => self.confirm(),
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
                    Phase::List if !self.picked.is_empty() => OK,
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
