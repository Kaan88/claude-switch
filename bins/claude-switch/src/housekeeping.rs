//! "Housekeeping…": a read-only inventory of what is left behind, with sizes
//! (`claude_switch_core::housekeeping`, DESIGN.md "Housekeeping"): grouped by kind, ordered by
//! total size (largest first), with collapsible sections, a top summary line, and per-item
//! safety hints based only on what the scan knows. The inventory runs off the window thread.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc;

use claude_switch_core::compact::{HandoverMarker, HandoverNote};
use claude_switch_core::housekeeping::{
    self as hk, Build, Drive, Found, GroupKind, ItemAction, Loose, OrphanMark, Places, Report, ReportItem, Safety,
    Worktree, size_text,
};
use claude_switch_core::marks::Marks;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::dialogs::{CANCEL, Dialog, Draw};
use crate::source::Source;
use crate::state::{AppState, Msg, Target};

pub const COMMAND: u32 = 253;
pub const LABEL: &str = "Housekeeping…";
const AGAIN: u32 = 45;
const ROW_H: f32 = 62.0;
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
    Item(ReportItem),
    /// A plain line of guidance or an error.
    Note {
        text: String,
        error: bool,
    },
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
        d.report = None;
        d.lines.clear();
        d.scroll = 0;
        d.open_notice = None;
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
            let expanded = self.expanded.contains(&group.kind);
            self.lines.push(Line::Head {
                kind: group.kind,
                title: group.title,
                detail: group.header_detail(),
                expanded,
            });
            if expanded {
                if group.items.is_empty() {
                    if let Some(hint) = group.empty_hint {
                        self.lines.push(Line::Note { text: hint.into(), error: false });
                    }
                } else {
                    self.lines.extend(group.items.iter().cloned().map(Line::Item));
                }
            }
        }
        self.lines.extend(report.problems.iter().map(|p| Line::Note { text: p.clone(), error: true }));
        let max_scroll = self.lines.len().saturating_sub(self.rows_in_view);
        self.scroll = self.scroll.min(max_scroll);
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
        let fixed = 136.0 + DIALOG_FOOTER;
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
            self.report.as_ref().map_or("Read-only inventory", |r| r.summary.as_str())
        };
        let summary_color = if self.looking { pal.muted } else { pal.text };
        let summary_face = if self.looking { Face::Ui } else { Face::Semibold };
        p.text(summary_face, 12.5, x, card.y + 60.0, summary_line, summary_color, width);

        let (status, color): (String, _) = match (&self.copy, &self.open_notice) {
            (CopyState::Done(Err(error)), _) => ((*error).into(), pal.danger),
            (CopyState::Copying(_), _) => ("Copying to clipboard…".into(), pal.muted),
            (_, Some(Err(error))) => (error.clone(), pal.danger),
            (_, Some(Ok(message))) => ((*message).into(), pal.muted),
            (CopyState::Done(Ok(())), None) => ("Copied to clipboard".into(), pal.muted),
            (CopyState::Ready, None) if self.looking => ("Read-only inventory".into(), pal.muted),
            (CopyState::Ready, None) => {
                ("Read-only inventory  ·  click a section to expand or collapse".into(), pal.muted)
            }
        };
        p.text(Face::Ui, 11.5, x, card.y + 78.0, &status, color, width);

        let list = Rect::new(x, card.y + 96.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let max_scroll = self.lines.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        let lines: Vec<(usize, Line)> = self.lines.iter().cloned().enumerate().skip(self.scroll).take(rows).collect();
        for (k, line) in lines {
            let r = Rect::new(list.x, list.y + (k - self.scroll) as f32 * ROW_H, list.w, ROW_H);
            match line {
                Line::Head { title, detail, expanded, .. } => {
                    let target = Target::Dialog(TOGGLE_GROUP + k as u32);
                    p.fill(r, pal.pane);
                    if d.hover == Some(target) {
                        p.rbox(r.inset(2.0), 4.0, pal.hover);
                    }
                    glyph::draw_disclosure(p, r.x + 16.0, r.cy(), 12.0, if expanded { 1.0 } else { 0.0 }, pal.muted);
                    p.text(Face::Semibold, 13.0, r.x + 30.0, r.y + 20.0, title, pal.text, r.w - 42.0);
                    p.text(Face::Ui, 12.0, r.x + 30.0, r.y + 39.0, &detail, pal.muted, r.w - 42.0);
                    p.fill(Rect::new(r.x, r.bottom() - p.px(), r.w, p.px()), pal.line);
                    d.hits.push((r, target));
                }
                Line::Note { text, error } => {
                    let colour = if error { pal.danger } else { pal.muted };
                    p.text(Face::Ui, 12.0, r.x + 20.0, r.cy(), &text, colour, r.w - 32.0);
                    p.fill(Rect::new(r.x + 10.0, r.bottom() - p.px(), r.w - 20.0, p.px()), pal.line);
                }
                Line::Item(item) => {
                    let tx = r.x + 20.0;
                    let size = if item.size > 0 { size_text(item.size) } else { String::new() };
                    let sw = if size.is_empty() { 0.0 } else { p.measure(Face::Semibold, 12.0, &size) + 12.0 };
                    let tw = (r.right() - 12.0 - sw - tx).max(0.0);
                    p.text(Face::Ui, 13.0, tx, r.y + 16.0, &item.title, pal.text, tw);
                    if !size.is_empty() {
                        p.text_right(Face::Semibold, 12.0, r.right() - 12.0, r.y + 16.0, &size, pal.text);
                    }

                    let summary_color = match item.safety {
                        Safety::LikelySafe => pal.text,
                        Safety::Unknown => pal.muted,
                        Safety::Keep => pal.warn,
                    };
                    p.text(
                        Face::Ui,
                        12.0,
                        tx,
                        r.y + 34.0,
                        &item.summary,
                        summary_color,
                        (r.right() - 12.0 - tx).max(0.0),
                    );

                    // Right-aligned row actions (non-destructive only).
                    let mut right_edge = r.right() - 8.0;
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
