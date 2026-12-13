//! "Housekeeping…": a read-only inventory of what is left behind, with sizes
//! (`claude_switch_core::housekeeping`, DESIGN.md "Housekeeping"): linked git worktrees of the
//! session folders' repositories, folders that once were worktrees, handover notes and
//! `marks.json` entries of sessions that are gone, and cargo's build output with each drive's
//! free space. The inventory runs off the window thread.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc;

use claude_switch_core::compact::{HandoverMarker, HandoverNote};
use claude_switch_core::housekeeping::{self as hk, Build, Drive, Found, Loose, Places, Worktree, size_text};
use claude_switch_core::marks::Marks;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw};
use crate::source::Source;
use crate::state::{AppState, Msg, Target};

pub const COMMAND: u32 = 253;
pub const LABEL: &str = "Housekeeping…";
const AGAIN: u32 = 45;
const ROW_H: f32 = 62.0;
const COPY_ROW: u32 = 1 << 30;
const COPY_FAILED: &str = "Could not copy text to the clipboard. Try again.";

/// What a background job sends the window.
pub struct Update {
    generation: u64,
    found: Found,
    marks: Vec<(String, Option<String>)>,
    marks_total: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    CopyCommand,
    CopyPath,
    Info,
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
    /// A plain line of guidance or an error.
    Note {
        text: String,
        error: bool,
    },
}

pub struct Housekeeping {
    looking: bool,
    generation: u64,
    lines: Vec<Line>,
    scroll: usize,
    rows_in_view: usize,
    copy: CopyState,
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
        d.looking = true;
        d.lines.clear();
        d.scroll = 0;
        if !matches!(d.copy, CopyState::Copying(_)) {
            d.copy = CopyState::Ready;
        }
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
                let places = Places {
                    home: Some(roots.home.clone()),
                    cargo_config_root: roots.home.parent().map(PathBuf::from),
                    ..places
                };
                self.housekeeping_run(generation, move || {
                    let mut found = hk::scan(&places, &roots, &config, &known);
                    let listed = match Marks::load_for_inventory(&roots) {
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
                                (id, name)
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
                marks: vec![("12345678-0000-4000-8000-000000000001".into(), Some("Tile cache review".into()))],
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
        Self { looking: true, generation: 0, lines: Vec::new(), scroll: 0, rows_in_view: 8, copy: CopyState::Ready }
    }

    fn apply(&mut self, update: Update) {
        if self.looking && update.generation == self.generation {
            self.lines = list_lines(&update.found, &update.marks, update.marks_total);
            self.looking = false;
        }
    }

    fn item(&self, at: usize) -> Option<&Item> {
        match self.lines.get(at) {
            Some(Line::Item(item)) => Some(item),
            _ => None,
        }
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
    if cfg!(windows) { powershell_path(&path) } else { format!("'{}'", path.replace('\'', "'\"'\"'")) }
}

fn powershell_path(path: &str) -> String {
    let mut quoted = String::from("'");
    for ch in path.chars() {
        if matches!(ch, '\'' | '‘' | '’' | '‚' | '‛') {
            quoted.push(ch);
        }
        quoted.push(ch);
    }
    quoted.push('\'');
    quoted
}

fn worktree_item(w: &Worktree) -> Item {
    let branch = w.branch.as_deref().map_or_else(|| "detached".to_owned(), |b| format!("branch {b}"));
    let mut state = vec!["Uncommitted work not checked".to_owned()];
    if w.gone {
        state.push("folder gone, git still lists it".to_owned());
    }
    if w.busy {
        state.push("in use".into());
    }
    if w.locked {
        state.push("locked in Git".into());
    }
    if w.prunable && !w.gone {
        state.push("Git marks this folder as prunable".into());
    }
    if let Some(error) = &w.history_error {
        state.push(format!("Commit history unavailable: {error}"));
    } else {
        state.push(match w.base.as_deref().zip(w.merged) {
            Some((base, true)) => format!("merged into {base}"),
            Some((base, false)) => format!("not merged into {base}"),
            None => "Merge status unknown".into(),
        });
        state.push(match w.unpushed {
            0 => "pushed".to_owned(),
            1 => "1 commit on no remote".to_owned(),
            n => format!("{n} commits on no remote"),
        });
    }
    state.push(w.path.display().to_string());
    let command = if w.gone {
        format!("git -C {} worktree prune --dry-run --verbose --expire now", shell_path(&w.repo))
    } else {
        format!("git -C {} status", shell_path(&w.path))
    };
    Item {
        what: What::CopyCommand,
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
        what: What::CopyCommand,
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

fn list_lines(found: &Found, marks: &[(String, Option<String>)], total: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let worktrees = found.worktrees.iter().map(worktree_item).collect();
    section(&mut lines, "Git worktrees", worktrees, "None besides the session folders' repositories", None);
    let loose = found.loose.iter().map(loose_item).collect();
    section(&mut lines, "Folders that once were worktrees", loose, "None", None);
    let notes = found.notes.iter().map(note_item).collect();
    section(&mut lines, "Handover notes", notes, "No saved notes", None);
    let detail = if found.transcripts_complete {
        let uncertain = |id: &str| found.uncertain_transcripts.contains(&id.to_ascii_lowercase());
        let uncertain_count = marks.iter().filter(|(id, _)| uncertain(id)).count();
        let mut detail = format!(
            "{} of {total} entries have missing transcripts · Switch prunes them after 90 days of observed absence",
            marks.len() - uncertain_count
        );
        if uncertain_count > 0 {
            detail.push_str(&format!(" · {uncertain_count} uncertain"));
        }
        detail
    } else {
        "Transcript check incomplete · marks may be uncertain".into()
    };
    lines.push(Line::Head { title: "Orphaned session marks".into(), detail });
    lines.extend(marks.iter().map(|(id, name)| {
        Line::Item(Item {
            what: What::Info,
            title: name.as_deref().unwrap_or(id).to_owned(),
            detail: if found.uncertain_transcripts.contains(&id.to_ascii_lowercase()) {
                format!("{id} · Uncertain: could not verify the hidden transcript")
            } else if name.is_some() {
                id.clone()
            } else {
                String::new()
            },
            size: 0,
            kept: None,
        })
    }));
    let unchecked = found
        .builds_using_includes
        .iter()
        .map(|folder| (folder, "Configured build folder not checked (config uses include)".to_owned()))
        .chain(
            found
                .unchecked_default_builds
                .iter()
                .map(|(folder, reason)| (folder, format!("Default build folder not checked ({reason})"))),
        )
        .map(|(folder, detail)| Item {
            what: What::Info,
            title: folder.display().to_string(),
            detail,
            size: 0,
            kept: None,
        });
    let builds: Vec<_> = found.builds.iter().map(build_item).chain(unchecked).collect();
    let no_builds = builds.is_empty();
    section(&mut lines, "Build output", builds, "None found", Some(drives_text(&found.drives)));
    if no_builds {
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
    let tree = |path: &str, branch: &str, merged: bool, unpushed: usize, size: u64| Worktree {
        repo: p("src/tiles"),
        path: p(path),
        branch: Some(branch.into()),
        base: Some("main".into()),
        merged: Some(merged),
        unpushed,
        locked: false,
        prunable: false,
        gone: false,
        size,
        busy: false,
        history_error: None,
    };
    let build = Build { path: drive.join("cargo-build").join("tiles"), drive: drive.clone(), size: 14_800_000_000 };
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
        let fixed = 118.0 + DIALOG_FOOTER;
        let rows = (((h - 48.0 - fixed) / ROW_H).floor() as usize).clamp(3, 11);
        self.rows_in_view = rows;
        let card = dialog_card(720.0, fixed + rows as f32 * ROW_H, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Housekeeping");
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;
        let (status, color) = match self.copy {
            CopyState::Done(Err(error)) => (error, pal.danger),
            CopyState::Done(Ok(())) => ("Copied to clipboard", pal.muted),
            CopyState::Copying(_) => ("Copying to clipboard…", pal.muted),
            CopyState::Ready if self.looking => ("Looking at worktrees, notes, marks and build output…", pal.muted),
            CopyState::Ready => ("Read-only inventory", pal.muted),
        };
        p.text(Face::Ui, 12.0, x, card.y + 62.0, status, color, width);
        let list = Rect::new(x, card.y + 80.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let max_scroll = self.lines.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        let lines: Vec<(usize, Line)> = self.lines.iter().cloned().enumerate().skip(self.scroll).take(rows).collect();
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
                Line::Item(item) => {
                    let tx = r.x + 12.0;
                    let size = if item.size > 0 { size_text(item.size) } else { String::new() };
                    let sw = if size.is_empty() { 0.0 } else { p.measure(Face::Ui, 12.0, &size) + 12.0 };
                    let tw = r.right() - 12.0 - sw - tx;
                    p.text(Face::Ui, 13.0, tx, r.y + 17.0, &item.title, pal.text, tw);
                    if !size.is_empty() {
                        p.text_right(Face::Ui, 12.0, r.right() - 12.0, r.y + 17.0, &size, pal.muted);
                    }
                    p.text(Face::Ui, 12.0, tx, r.y + 35.0, &item.detail, pal.muted, r.right() - 12.0 - tx);
                    if let Some(why) = &item.kept {
                        let text = format!("Only listed: {why}");
                        let copy = matches!(item.what, What::CopyCommand | What::CopyPath);
                        let space = if copy { 112.0 } else { 12.0 };
                        p.text(Face::Ui, 12.0, tx, r.y + 52.0, &text, pal.warn, r.right() - space - tx);
                        if copy && !matches!(self.copy, CopyState::Copying(_)) {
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
            }
        }
        p.restore(clip);
        if self.looking {
            d.footer(p, footer, &[("Close", false, CANCEL)]);
        } else {
            d.footer(p, footer, &[("Close", true, CANCEL), ("Look again", false, AGAIN)]);
        }
    }

    pub(crate) fn click(&mut self, st: &mut AppState, id: u32) -> bool {
        match id {
            CANCEL => return false,
            AGAIN if !self.looking => st.housekeeping_look(self),
            id if id >= COPY_ROW && !self.looking && !matches!(self.copy, CopyState::Copying(_)) => {
                if let Some(item) = self.item((id - COPY_ROW) as usize) {
                    let text = match item.what {
                        What::CopyCommand => item.kept.as_deref(),
                        What::CopyPath => Some(item.title.as_str()),
                        What::Info => None,
                    };
                    if let (Some(text), Some(proxy)) = (text, st.proxy.clone()) {
                        let text = text.to_owned();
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
            _ => {}
        }
        true
    }

    pub(crate) fn key(&mut self, st: &mut AppState, key: &KeyName) -> bool {
        match key {
            KeyName::Escape => return false,
            KeyName::Enter if !self.looking => return self.click(st, CANCEL),
            KeyName::Up => self.scroll_by(-1),
            KeyName::Down => self.scroll_by(1),
            KeyName::PageUp => self.scroll_by(-(self.rows_in_view as isize)),
            KeyName::PageDown => self.scroll_by(self.rows_in_view as isize),
            _ => {}
        }
        true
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
