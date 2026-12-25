//! The folder, account and app picker for a new session.

use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::App;
use claude_switch_core::config::ChatEngine;
use claude_switch_core::housekeeping::{CreatedWorktree, add_worktree, folder_in_worktree, undo_worktree};
use claude_switch_core::sessions::folder_key;
use mdshared_app::job::{Cancel, Job};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};
use mdshared_ui::textfield::{FieldColors, FieldHit, TextField};

use super::{CANCEL, Dialog, Draw, FIELD, OK};
use crate::folder_defaults::{CLI, DESKTOP, draw_app};
use crate::native_chat_tab::choices::NativeChoices;
use crate::recent_folders::clean;
use crate::state::{AppState, PollJob, Target, poll_job};

#[path = "newsession/list.rs"]
mod list;
use list::List;
#[path = "newsession/terminal.rs"]
mod terminal;

/// A folder row's hit is `ROW` plus its place in the filtered list.
const ROW: u32 = 1000;
const PREVIOUS: u32 = 20;
const NEXT: u32 = 21;
const BROWSE: u32 = 22;
const BROWSE_W: f32 = 84.0;
/// "Open in JSON mode".
const JSON_BOX: u32 = 23;
/// The dialog's keyboard stops. The folder list is entered with the arrows, not with Tab.
const FOLDER: u8 = 0;
const ACCOUNT: u8 = 1;
const APP: u8 = 2;
const LIST: u8 = 3;
const JSON: u8 = 4;
const KIND: u8 = 5;
const WORKTREE: u8 = 6;
const BROWSE_FOCUS: u8 = 7;
const START: u8 = 8;
const CLOSE: u8 = 9;
const WORKTREE_BOX: u32 = 24;
/// What a new worktree starts from (`add_worktree`: the folder's checked-out commit).
const WORKTREE_NOTE: &str = "From the last commit, not your uncommitted work.";
const WORKTREE_NOTE_H: f32 = 21.0;
/// From a control's top up to the middle of its label, clear of the control's focus ring.
const LABEL_UP: f32 = 13.0;
/// From the folder field's bottom to the recent folders, with their label.
const LIST_LABEL_H: f32 = 28.0;
/// Between the native model and what its list says of its speed.
const NOTE_UP: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Claude,
    Native,
    Codex,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Claude, Self::Native, Self::Codex];

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Native => "Native",
            Self::Codex => "Codex",
        }
    }

    fn id(self) -> u32 {
        25 + self as u32
    }
}

/// The room for the account's label under the kinds, beside the rows' `pitch`.
fn account_gap(pitch: f32) -> f32 {
    if pitch > 40.0 { 21.0 } else { 15.0 }
}

struct FolderCheck {
    /// What the job is doing, for the line above the recent folders.
    note: &'static str,
    job: Job<FolderOutcome>,
}

/// A worktree made for this start. Dropped before a session took it (the window was closed or its
/// choices changed while Git worked), it is taken back.
struct NewWorktree {
    project: PathBuf,
    name: String,
    made: Option<CreatedWorktree>,
    /// Where the session starts in it: the project folder's own place in its checkout.
    start: PathBuf,
    /// That place, when the commit does not have it and `start` is the worktree's top.
    missing: Option<String>,
}

impl NewWorktree {
    fn make(project: &Path, name: String) -> Result<Self, String> {
        let made = add_worktree(project, &name).map_err(|e| worktree_refusal(&e.to_string()))?;
        let (start, missing) = match folder_in_worktree(project, &made) {
            Ok(folder) => (folder, None),
            Err(place) => (made.path.clone(), Some(place)),
        };
        Ok(Self { project: project.to_owned(), name, made: Some(made), start, missing })
    }
}

impl Drop for NewWorktree {
    fn drop(&mut self) {
        if let Some(made) = self.made.take() {
            let (project, name) = (std::mem::take(&mut self.project), std::mem::take(&mut self.name));
            // Off the window thread. Left where it is if that fails: Housekeeping lists it.
            std::thread::spawn(move || undo_worktree(&project, &name, &made));
        }
    }
}

/// Why Git made no worktree, in the window's words where its own say too little.
fn worktree_refusal(said: &str) -> String {
    if said.contains("not a git repository") {
        "This folder is not a Git repository, so it cannot have a worktree.".into()
    } else if said.contains("invalid reference: HEAD") || said.contains("not a valid object name") {
        "This repository has no commit yet. A worktree starts from one.".into()
    } else {
        format!("Could not create the worktree: {said}")
    }
}

const SUBMODULES: &str =
    "The new worktree has no submodules yet. To fetch them, run: git submodule update --init --recursive";

enum FolderOutcome {
    Ready(PathBuf),
    Worktree(NewWorktree),
    WorktreeRefused(String),
    Creatable(PathBuf),
    Missing,
    CreateFailed(PathBuf, String),
    Cancelled,
}

pub struct NewSession {
    field: TextField,
    hit: Option<FieldHit>,
    list: List,
    accounts: Vec<(String, String)>,
    account: usize,
    app: App,
    folder_key: Option<String>,
    focus: u8,
    error: Option<&'static str>,
    /// The absolute folder the picker shows (opened on, or picked from the list or Browse).
    /// Relative input resolves against this rather than Switch's launch directory; when `None`,
    /// relative input is refused with [`FULL_PATH`].
    base: Option<PathBuf>,
    kind: Kind,
    native: NativeChoices,
    worktree: bool,
    launch_error: Option<String>,
    /// Start found this folder missing and offered to create it: Start again with the same path
    /// creates it. Any edit of the field withdraws the offer.
    create: Option<PathBuf>,
    /// Folder validation, missing-folder probe and confirmed creation running off the window thread.
    checking: Option<FolderCheck>,
    /// Browse's starting-folder `is_dir()` probe running off the window thread so a dead share
    /// never freezes Browse, and closing or editing the dialog cancels it before any OS picker opens.
    browsing: Option<Job<Option<PathBuf>>>,
    /// "Open in JSON mode" is offered: Settings › Chat talks to Claude Code through the terminal
    /// (on JSON a new session opens in JSON mode anyway), and this is not a folder-only picker.
    json_offered: bool,
    /// "Open in JSON mode" is ticked: Start opens the new session as a one-off JSON tab
    /// (`AppState::open_json`'s path; owner, 2026-12-03). Off each time the dialog opens, never
    /// saved, and for the CLI only.
    json: bool,
    /// The desktop app is not installed: Desktop is greyed out.
    desktop_missing: bool,
    /// The account was chosen by the folder's remembered default (not by the user here).
    remembered: bool,
    /// Plain terminals share the folder controls, never the session options or account.
    terminal: Option<terminal::Terminal>,
}

impl Drop for NewSession {
    fn drop(&mut self) {
        if let Some(check) = &self.checking {
            check.job.cancel();
        }
        if let Some(browse) = &self.browsing {
            browse.cancel();
        }
    }
}

impl AppState {
    pub fn ask_new_session(&mut self) {
        if self.cc_update_queue(crate::cc_update::Queued::NewSession) {
            return;
        }
        self.check_folders();
        self.dialog = Some(Dialog::NewSession(Box::new(NewSession::new(self))));
    }

    /// Opens the system's folder picker at `start` (already probed off the window thread); the
    /// choice comes back as [`crate::state::Msg::FolderPicked`].
    fn open_folder_picker(&self, start: Option<&Path>) {
        if self.source.is_demo() {
            return;
        }
        let proxy = self.proxy.clone();
        mdshared_ui::platform::pick_folder_async(start, move |folder| {
            if let Some(folder) = folder
                && let Some(proxy) = proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(crate::state::Msg::FolderPicked(folder));
            }
        });
    }

    /// Brings an open New session dialog's folder list up to date.
    pub(crate) fn reload_new_session(&mut self) {
        if let Some(Dialog::NewSession(mut picker)) = self.dialog.take_if(|d| matches!(d, Dialog::NewSession(_))) {
            picker.list.set_folders(self.recent_folders());
            self.dialog = Some(Dialog::NewSession(picker));
        }
    }

    /// The tooltip of a control of the open dialog: a listed folder's full path.
    pub(crate) fn dialog_tip(&self, target: Target) -> Option<String> {
        if matches!((&self.dialog, target), (Some(Dialog::NewSession(_)), Target::Dialog(JSON_BOX))) {
            return Some("Chat talks to Claude Code directly instead of typing into a terminal. Gains: no terminal screen to read. Loses: MCP servers' questions are declined, and some commands only work in the terminal.".into());
        }
        let (Some(Dialog::NewSession(picker)), Target::Dialog(id)) = (&self.dialog, target) else { return None };
        if let Some(tip) = picker.terminal_tip(id) {
            return Some(tip);
        }
        let folder = picker.list.folder(id.checked_sub(ROW)? as usize)?;
        Some(folder.path.to_string_lossy().into_owned())
    }

    fn folder_list(&mut self) -> Option<&mut List> {
        match &mut self.dialog {
            Some(Dialog::NewSession(picker)) if !picker.editing_terminal_default() => Some(&mut picker.list),
            _ => None,
        }
    }

    /// A press on the folder list's scrollbar; true when it took it.
    pub(crate) fn folder_scroll_press(&mut self, x: f32, y: f32, now: std::time::Instant) -> bool {
        self.folder_list().is_some_and(|list| list.scroll_press(x, y, now))
    }

    /// The pointer moved; true while it drags the folder list's scrollbar.
    pub(crate) fn folder_scroll_drag(&mut self, x: f32, y: f32) -> bool {
        self.folder_list().is_some_and(|list| list.scroll_drag(x, y))
    }

    /// Ends a press on the folder list's scrollbar; true when there was one.
    pub(crate) fn folder_scroll_release(&mut self, x: f32, y: f32) -> bool {
        self.folder_list().is_some_and(|list| list.scroll_release(x, y))
    }

    /// A lost press on the folder list's scrollbar: the paging stops.
    pub(crate) fn folder_scroll_cancel(&mut self) -> bool {
        self.folder_list().is_some_and(|list| list.scroll_cancel())
    }

    /// When the folder list's held track pages next.
    pub(crate) fn folder_scroll_deadline(&self) -> Option<std::time::Instant> {
        match &self.dialog {
            Some(Dialog::NewSession(picker)) if !picker.editing_terminal_default() => picker.list.scroll_deadline(),
            _ => None,
        }
    }

    /// The held track's repeat; true when the list moved.
    pub(crate) fn folder_scroll_tick(&mut self, now: std::time::Instant) -> bool {
        self.folder_list().is_some_and(|list| list.scroll_tick(now))
    }

    /// Puts a picked folder into the New session dialog, if it is still open.
    pub fn new_session_folder_picked(&mut self, folder: &Path) {
        if let Some(Dialog::NewSession(mut picker)) = self.dialog.take_if(|d| matches!(d, Dialog::NewSession(_))) {
            picker.picked(self, folder);
            self.dialog = Some(Dialog::NewSession(picker));
        }
    }

    /// Collects the New session picker's background folder check and Browse probe. Uses
    /// [`poll_job`] (`take()` -> `running()` -> second `take()`) so neither wake race drops or
    /// stalls a finished job.
    pub fn take_new_session_job(&mut self, now: Instant) -> bool {
        self.take_new_session_job_with(now, AppState::open_folder_picker)
    }

    fn take_new_session_job_with(&mut self, now: Instant, open_picker: impl FnOnce(&AppState, Option<&Path>)) -> bool {
        let Some(Dialog::NewSession(mut picker)) = self.dialog.take_if(|d| matches!(d, Dialog::NewSession(_))) else {
            return false;
        };
        let (mut changed, close) = picker.poll_terminal(self);
        if close {
            return true;
        }
        if let Some(job) = &picker.browsing {
            match poll_job(job) {
                PollJob::Done(start) => {
                    let cancelled = job.cancelled();
                    picker.browsing = None;
                    if !cancelled {
                        open_picker(self, start.as_deref());
                    }
                    changed = true;
                }
                PollJob::Panicked => {
                    picker.browsing = None;
                    open_picker(self, None);
                    changed = true;
                }
                PollJob::Pending => {}
            }
        }
        let outcome = match &picker.checking {
            Some(check) => match poll_job(&check.job) {
                PollJob::Done(outcome) => outcome,
                PollJob::Panicked => FolderOutcome::Missing,
                PollJob::Pending => {
                    self.dialog = Some(Dialog::NewSession(picker));
                    return changed;
                }
            },
            None => {
                self.dialog = Some(Dialog::NewSession(picker));
                return changed;
            }
        };
        picker.checking = None;
        match outcome {
            FolderOutcome::Ready(cwd) => {
                picker.cancel_browse();
                if picker.launch(self, now, &cwd) {
                    self.dialog = Some(Dialog::NewSession(picker));
                }
            }
            FolderOutcome::Worktree(mut tree) => {
                picker.cancel_browse();
                match (picker.accounts.get(picker.account), tree.made.take()) {
                    (Some((slug, _)), Some(made)) => {
                        let json = picker.json_wanted();
                        self.new_session_with_options(now, App::Cli, slug, &tree.project, json, Some(&tree.start));
                        if let Some(place) = &tree.missing {
                            self.toast(
                                format!(
                                    "“{place}” is not in the last commit: the session starts at the new worktree's top."
                                ),
                                now,
                            );
                        }
                        if made.has_submodules {
                            self.toast(SUBMODULES.into(), now);
                        }
                    }
                    (_, made) => {
                        tree.made = made;
                        self.dialog = Some(Dialog::NewSession(picker));
                    }
                }
            }
            FolderOutcome::WorktreeRefused(why) => {
                picker.launch_error = Some(why);
                picker.focus = WORKTREE;
                self.dialog = Some(Dialog::NewSession(picker));
            }
            FolderOutcome::Creatable(path) => {
                picker.create = Some(path);
                picker.error = Some(OFFER);
                picker.focus = FOLDER;
                self.dialog = Some(Dialog::NewSession(picker));
            }
            FolderOutcome::Missing => {
                picker.error = Some(MISSING);
                picker.focus = FOLDER;
                self.dialog = Some(Dialog::NewSession(picker));
            }
            FolderOutcome::CreateFailed(path, err) => {
                picker.launch_error = Some(format!("Could not create {}: {err}", path.display()));
                picker.focus = FOLDER;
                self.dialog = Some(Dialog::NewSession(picker));
            }
            FolderOutcome::Cancelled => {
                self.dialog = Some(Dialog::NewSession(picker));
            }
        }
        true
    }
}

/// Turns `text` into one cleaned absolute path without touching the disk. Relative input resolves
/// against `base` (the folder the picker shows); when `base` is `None` or not absolute, relative
/// input is refused with [`FULL_PATH`].
fn resolve_folder(text: &str, base: Option<&Path>) -> Result<PathBuf, &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Enter a folder.");
    }
    let raw = Path::new(trimmed);
    let full = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        let Some(base) = base.filter(|p| p.is_absolute()) else {
            return Err(FULL_PATH);
        };
        let joined = base.join(raw);
        // On Windows, `base.join("D:foo")` keeps the drive-relative path; refuse that too.
        if !joined.is_absolute() {
            return Err(FULL_PATH);
        }
        joined
    };
    let path = clean(&full);
    if path.as_os_str().is_empty() { Err("Enter a folder.") } else { Ok(path) }
}

fn folder_from_text(
    text: &str,
    base: Option<&Path>,
    is_dir: impl FnOnce(&Path) -> bool,
) -> Result<PathBuf, &'static str> {
    let path = resolve_folder(text, base)?;
    if !is_dir(&path) { Err(MISSING) } else { Ok(path) }
}

struct FolderAsk {
    path: PathBuf,
    creating: bool,
    explicit_full: bool,
    /// The name of the worktree to make from the folder.
    worktree: Option<String>,
}

fn check_folder_with(
    ask: FolderAsk,
    cancel: &Cancel,
    create_dir: impl FnOnce(&Path) -> std::io::Result<()>,
    is_dir: impl FnOnce(&Path) -> bool,
    is_creatable: impl FnOnce(&Path) -> bool,
) -> FolderOutcome {
    let FolderAsk { path, creating, explicit_full, worktree } = ask;
    if cancel.cancelled() {
        return FolderOutcome::Cancelled;
    }
    if creating && let Err(e) = create_dir(&path) {
        return FolderOutcome::CreateFailed(path, e.to_string());
    }
    if cancel.cancelled() {
        return FolderOutcome::Cancelled;
    }
    if is_dir(&path) {
        let Some(name) = worktree.filter(|_| !cancel.cancelled()) else { return FolderOutcome::Ready(path) };
        return NewWorktree::make(&path, name).map_or_else(FolderOutcome::WorktreeRefused, FolderOutcome::Worktree);
    }
    if cancel.cancelled() {
        return FolderOutcome::Cancelled;
    }
    if explicit_full && is_creatable(&path) { FolderOutcome::Creatable(path) } else { FolderOutcome::Missing }
}

const MISSING: &str = "That folder does not exist or is not accessible.";
const OFFER: &str = "That folder does not exist. Press Start again to create it.";
const FULL_PATH: &str = "Type a full path.";

/// Whether a missing `path` may be created: a full path (a drive or a share) that names no file,
/// under a folder that exists, however deep the missing part goes.
fn creatable(path: &Path) -> bool {
    path.is_absolute() && !path.exists() && path.ancestors().skip(1).find(|a| a.exists()).is_some_and(|a| a.is_dir())
}

impl NewSession {
    fn new(st: &AppState) -> Self {
        let accounts: Vec<_> = st.config.accounts.iter().map(|a| (a.slug.clone(), a.name.clone())).collect();
        let mut field = crate::fieldmouse::undoable();
        let selected = st.selected_session().map(|s| &s.cwd).filter(|p| !p.as_os_str().is_empty());
        let initial = selected.cloned().unwrap_or_else(|| st.source.home());
        let base = initial.is_absolute().then(|| clean(&initial));
        field.set_text(&initial.to_string_lossy());
        field.select_all();
        let mut picker = Self {
            field,
            hit: None,
            list: List::new(st.recent_folders()),
            accounts,
            account: 0,
            app: App::Cli,
            folder_key: None,
            focus: 0,
            error: None,
            base,
            kind: Kind::Claude,
            native: NativeChoices::new(&st.config.native_agent.endpoints),
            worktree: false,
            launch_error: None,
            create: None,
            checking: None,
            browsing: None,
            json_offered: st.config.chat.engine() == ChatEngine::Terminal,
            json: false,
            desktop_missing: st.desktop_missing(),
            remembered: false,
            terminal: None,
        };
        picker.sync_defaults(st);
        picker
    }

    /// Existing entry points open the same picker with the requested kind or app selected.
    pub(crate) fn for_kind(st: &AppState, kind: Kind) -> Self {
        let mut picker = Self::new(st);
        picker.kind = kind;
        picker
    }

    pub(crate) fn desktop(st: &AppState) -> Self {
        let mut picker = Self::new(st);
        if !picker.desktop_missing {
            picker.app = App::Desktop;
        }
        picker
    }

    pub(super) fn refresh_native_models(&mut self, st: &AppState) {
        self.native.refresh(&st.config.native_agent.endpoints);
    }

    fn set_kind(&mut self, kind: Kind) {
        self.cancel_check();
        self.launch_error = None;
        self.kind = kind;
        self.focus = KIND;
    }

    /// The cleaned absolute folder the current field text refers to, using `self.base` for
    /// relative input so defaults, list selection, Browse and Start all see the same path.
    fn current_folder(&self) -> Option<PathBuf> {
        resolve_folder(self.field.text(), self.base.as_deref()).ok()
    }

    fn sync_defaults(&mut self, st: &AppState) {
        if self.terminal.is_some() {
            return;
        }
        let resolved = self.current_folder();
        let cwd = resolved.as_deref().unwrap_or_else(|| Path::new(self.field.text().trim()));
        let key = folder_key(cwd);
        if self.folder_key.as_ref() != Some(&key) {
            let (slug, _) = st.folder_open(cwd, App::Cli);
            self.account = self.accounts.iter().position(|(a, _)| a == slug).unwrap_or(0);
            // Only a saved default chooses the app, and only the CLI: a new session in the desktop
            // app has no folder, so the folder cannot choose Desktop.
            if st.marks.folder_default_parts(&key).is_some_and(|(_, app)| app == App::Cli) {
                self.app = App::Cli;
            }
            self.remembered = st.marks.folder_default(&key).is_some_and(|(a, _)| a == slug);
            self.folder_key = Some(key);
        }
    }

    pub(super) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        if self.terminal.is_some() {
            self.draw_terminal(d, p, w, h);
            return;
        }
        let wide = w >= 600.0;
        let claude = self.kind == Kind::Claude;
        // At narrow widths the folder and kind stack. Reserve their controls before giving
        // the recent list its rows, so the footer stays reachable in a short window.
        // `head`: from the card's top to the first controls, whose labels sit [`LABEL_UP`] above them.
        let (pitch, button_h, head, gap, bottom) = if wide || h >= 580.0 {
            (41.0, 35.0, 81.0, 32.0, 20.0)
        } else if h >= 510.0 {
            (31.0, 25.0, 77.0, 30.0, 10.0)
        } else {
            (28.0, 24.0, 72.0, 28.0, 8.0)
        };
        // The kinds, then the account and its label, the app, the ticks and the worktree's line.
        let rows = if claude { 3 + usize::from(self.json_offered) } else { 1 };
        let folder_h = button_h + LIST_LABEL_H;
        // The room under them, for the longest note, so that stepping through the models moves nothing.
        let note_h = if claude {
            WORKTREE_NOTE_H
        } else if self.kind == Kind::Native {
            let w = dialog_card(680.0, h, w, h).w - 2.0 * DIALOG_PAD;
            let w = if wide { (w - 24.0) / 2.0 } else { w };
            let notes = self.native.list.iter().filter_map(|m| m.note.as_deref());
            notes
                .map(|note| NOTE_UP + p.paragraph_height_wrapped(Face::Ui, 12.0, w, note, Wrap::Words))
                .fold(0.0, f32::max)
        } else {
            0.0
        };
        let options_h = button_h + account_gap(pitch) + rows as f32 * pitch + note_h;
        // `dialog_card` keeps 48 of the window's height clear.
        let available = h - 48.0 - head - bottom - DIALOG_FOOTER;
        let list_height = self.list.height(available - folder_h - if wide { 0.0 } else { gap + options_h });
        let body_h =
            if wide { (folder_h + list_height).max(options_h) } else { folder_h + list_height + gap + options_h };
        let card = dialog_card(680.0, head + body_h + bottom + DIALOG_FOOTER, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "New session");
        let x = card.x + DIALOG_PAD;
        let content_w = card.w - 2.0 * DIALOG_PAD;
        let width = if wide { (content_w - 24.0) / 2.0 } else { content_w };
        let top = card.y + head;
        self.draw_folder(d, p, Rect::new(x, top, width, button_h), list_height);
        let (ox, oy) = if wide { (x + width + 24.0, top) } else { (x, top + folder_h + list_height + gap) };
        self.draw_options(d, p, Rect::new(ox, oy, width, button_h), pitch);
        let buttons = [(self.start_label(), true, OK), ("Cancel", false, CANCEL)];
        if self.checking.is_some() {
            d.footer_disabled(p, footer, &buttons, &[OK]);
        } else {
            d.footer(p, footer, &buttons);
        }
        let id = match self.focus {
            START => OK,
            CLOSE => CANCEL,
            _ => return,
        };
        if let Some((r, _)) = d.hits.iter().rev().find(|(_, target)| *target == Target::Dialog(id)) {
            mdshared_ui::focus::draw_ring(p, &d.pal, *r, 5.0);
        }
    }

    /// The selected model's name and endpoint as shown, and what its list says of its speed.
    fn native_shown(&self) -> Option<(&str, &str, Option<&str>)> {
        self.native.current().map(|m| (m.shown_name(), m.provider.as_str(), m.note.as_deref()))
    }

    /// The main button's label.
    pub(crate) fn start_label(&self) -> &'static str {
        if self.kind == Kind::Native && self.native.list.is_empty() {
            "Set up endpoint…"
        } else if self.checking.is_some() {
            "Checking…"
        } else if self.create.is_some() && !self.folder_unused() {
            "Create and start"
        } else {
            "Start session"
        }
    }

    #[cfg(test)]
    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    fn draw_folder(&mut self, d: &mut Draw<'_>, p: &mut Painter, row: Rect, list_height: f32) {
        let pal = d.pal;
        let unused = self.folder_unused();
        let label = if unused { "Folder · Desktop asks for its own" } else { "Folder" };
        p.text(Face::Ui, 12.0, row.x, row.y - LABEL_UP, label, pal.muted, row.w);
        let fr = Rect::new(row.x, row.y, row.w - BROWSE_W - 6.0, row.h);
        d.button(p, Rect::new(fr.right() + 6.0, fr.y, BROWSE_W, fr.h), "Browse…", false, BROWSE);
        if self.focus == BROWSE_FOCUS {
            mdshared_ui::focus::draw_ring(p, &pal, Rect::new(fr.right() + 6.0, fr.y, BROWSE_W, fr.h), 5.0);
        }
        let typing = self.focus == FOLDER;
        p.frame(fr, 5.0, pal.field, if typing { pal.accent } else { pal.line });
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        let inner = crate::fieldmouse::text_area(fr);
        self.field.draw(p, inner, Face::Ui, 13.0, &colors, "Search recent folders…", typing, true);
        self.hit = crate::fieldmouse::hit(p, inner, 13.0);
        d.hits.push((fr, Target::Dialog(FIELD)));
        let y = fr.bottom() + 17.0;
        // A reason longer than the line takes its room from the list.
        let mut extra = 0.0;
        if let Some(error) = self.launch_error.as_deref().or(self.error) {
            let tall = p.paragraph_wrapped(Face::Ui, 12.0, row.x, y - 8.0, row.w, error, d.danger_ink(), Wrap::Words);
            extra = (tall - 17.0).max(0.0);
        } else if let Some(check) = &self.checking {
            p.text(Face::Ui, 12.0, row.x, y, check.note, pal.muted, row.w);
        } else {
            p.text(Face::Ui, 12.0, row.x, y, "Recent folders", pal.muted, row.w);
            if let Some(count) = self.list.count() {
                p.text_right(Face::Ui, 12.0, row.right(), y, &count, pal.muted);
            }
        }
        let chosen = self.current_folder().map_or_else(String::new, |p| folder_key(&p));
        if list_height - extra >= list::ROW_H {
            let area = Rect::new(row.x, y + 11.0 + extra, row.w, self.list.height(list_height - extra));
            self.list.draw(d, p, area, &chosen, self.focus == LIST);
        }
    }

    fn draw_options(&self, d: &mut Draw<'_>, p: &mut Painter, mut row: Rect, pitch: f32) {
        let pal = d.pal;
        p.text(Face::Ui, 12.0, row.x, row.y - LABEL_UP, "Session kind", pal.muted, row.w);
        let third = (row.w - 12.0) / 3.0;
        for (i, kind) in Kind::ALL.into_iter().enumerate() {
            let r = Rect::new(row.x + i as f32 * (third + 6.0), row.y, third, row.h);
            d.choice(p, r, kind.label(), self.kind == kind, kind.id());
            if self.kind == kind {
                self.focus_ring(d, p, r, KIND);
            }
        }
        row.y += pitch + account_gap(pitch);
        match self.kind {
            Kind::Codex => {
                p.paragraph_wrapped(
                    Face::Ui,
                    12.0,
                    row.x,
                    row.y - 12.0,
                    row.w,
                    "Uses your Codex CLI setup in a terminal tab. No Claude account is used.",
                    pal.muted,
                    Wrap::Words,
                );
                return;
            }
            Kind::Native if self.native.list.is_empty() => {
                p.paragraph_wrapped(
                    Face::Ui,
                    12.0,
                    row.x,
                    row.y - 12.0,
                    row.w,
                    "Add an endpoint and read its models in Native tabs settings first.",
                    pal.muted,
                    Wrap::Words,
                );
                return;
            }
            _ => {}
        }
        let native = self.native_shown().filter(|_| self.kind == Kind::Native);
        let (label, name, count) = if let Some((name, endpoint, _)) = native {
            (format!("Native model · {endpoint}"), name, self.native.list.len())
        } else {
            let name = self.accounts.get(self.account).map_or("No account", |(_, name)| name);
            let remembered = if self.remembered { " · remembered for this folder" } else { "" };
            (format!("Claude account{remembered}"), name, self.accounts.len())
        };
        p.text(Face::Ui, 12.0, row.x, row.y - 11.0, &label, pal.muted, row.w);
        p.frame(row, 5.0, pal.field, if self.focus == ACCOUNT { pal.accent } else { pal.line });
        p.text_center(
            Face::Semibold,
            13.0,
            Rect::new(row.x + 39.0, row.y, (row.w - 78.0).max(1.0), row.h),
            name,
            pal.text,
        );
        if count > 1 {
            d.button(p, Rect::new(row.x + 2.0, row.y + 2.0, 33.0, row.h - 4.0), "‹", false, PREVIOUS);
            d.button(p, Rect::new(row.right() - 35.0, row.y + 2.0, 33.0, row.h - 4.0), "›", false, NEXT);
        }
        if self.kind != Kind::Claude {
            if let Some((_, _, Some(note))) = native {
                p.paragraph_wrapped(Face::Ui, 12.0, row.x, row.bottom() + NOTE_UP, row.w, note, pal.muted, Wrap::Words);
            }
            return;
        }
        row.y += pitch;
        draw_app(d, p, row, self.app, self.desktop_missing);
        self.focus_ring(d, p, row, APP);
        if self.json_enabled() {
            row.y += pitch;
            d.tick_row(p, row, "Open in JSON mode", self.json, true, JSON_BOX);
            self.focus_ring(d, p, row, JSON);
        }
        if !self.folder_unused() {
            row.y += pitch;
            d.tick_row(p, row, "Use a new worktree", self.worktree, true, WORKTREE_BOX);
            self.focus_ring(d, p, row, WORKTREE);
            p.text(Face::Ui, 12.0, row.x, row.bottom() + 13.0, WORKTREE_NOTE, pal.muted, row.w);
        }
    }

    fn focus_ring(&self, d: &Draw<'_>, p: &mut Painter, r: Rect, stop: u8) {
        if self.focus == stop {
            mdshared_ui::focus::draw_ring(p, &d.pal, r, 5.0);
        }
    }

    /// Desktop is chosen: it asks for its own folder, so the field is not used.
    fn folder_unused(&self) -> bool {
        self.terminal.is_none() && self.kind == Kind::Claude && self.app == App::Desktop
    }

    fn json_enabled(&self) -> bool {
        self.kind == Kind::Claude && self.json_offered && self.app == App::Cli
    }

    fn worktree_wanted(&self) -> bool {
        self.worktree && self.terminal.is_none() && self.kind == Kind::Claude && self.app == App::Cli
    }

    fn json_wanted(&self) -> bool {
        self.json && self.json_enabled()
    }

    fn step_account(&mut self, forward: bool) {
        let n = if self.kind == Kind::Native { self.native.list.len() } else { self.accounts.len() };
        if n > 1 {
            if self.kind == Kind::Native {
                self.cancel_check();
                self.native.pick((self.native.at + if forward { 1 } else { n - 1 }) % n);
                return;
            }
            self.cancel_check();
            self.account = (self.account + if forward { 1 } else { n - 1 }) % n;
            self.remembered = false;
        }
    }

    fn set_app(&mut self, app: App) {
        if self.app != app {
            self.cancel_check();
            self.app = app;
        }
    }

    fn toggle_json(&mut self) {
        self.cancel_check();
        self.json = !self.json;
    }

    /// A choice changed: the check for the old ones, and what was said about them, go.
    fn cancel_check(&mut self) {
        self.launch_error = None;
        if let Some(check) = self.checking.take() {
            check.job.cancel();
        }
    }

    fn cancel_browse(&mut self) {
        if let Some(browse) = self.browsing.take() {
            browse.cancel();
        }
    }

    fn start_browse_probe_with<D>(&mut self, st: &mut AppState, candidate: PathBuf, is_dir: D)
    where
        D: FnOnce(&Path) -> bool + Send + 'static,
    {
        match Job::start(st.wake_fn(), move |cancel, _| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if cancel.cancelled() {
                    return None;
                }
                is_dir(&candidate).then_some(candidate)
            }))
            .unwrap_or(None)
        }) {
            Ok(job) => self.browsing = Some(job),
            Err(e) => self.launch_error = Some(format!("Could not browse for a folder: {e}")),
        }
    }

    fn launch(&mut self, st: &mut AppState, now: Instant, cwd: &Path) -> bool {
        if self.terminal.is_some() {
            return self.start_terminal(st, now, cwd);
        }
        let result = match self.kind {
            Kind::Native => {
                let Some((endpoint, model)) = self.native.target() else { return true };
                let tab = crate::native_chat_tab::NativeTab {
                    scheduled: None,
                    session: crate::opencode_chat::new_session_id(),
                    endpoint,
                    model,
                    mode: crate::native_chat_tab::NativeMode::NEW_TAB,
                    effort: None,
                    network: false,
                };
                st.open_native_agent_tab(cwd, Some(tab), None).map(|_| ())
            }
            Kind::Codex => st.open_codex_tab(cwd, None).map(|_| ()),
            Kind::Claude => {
                let Some((slug, _)) = self.accounts.get(self.account) else { return true };
                // Only the demo comes here with a worktree wanted: it makes none and says what it would do.
                let tree = self.worktree_wanted().then(|| cwd.join(".claude").join("worktrees").join("demo"));
                st.new_session_with_options(now, self.app, slug, cwd, self.json_wanted(), tree.as_deref());
                Ok(())
            }
        };
        if let Err(e) = result {
            self.launch_error = Some(e);
            return true;
        }
        false
    }

    fn start_check_with<C, D, R>(
        &mut self,
        st: &mut AppState,
        ask: FolderAsk,
        create_dir: C,
        is_dir: D,
        is_creatable: R,
    ) where
        C: FnOnce(&Path) -> std::io::Result<()> + Send + 'static,
        D: FnOnce(&Path) -> bool + Send + 'static,
        R: FnOnce(&Path) -> bool + Send + 'static,
    {
        self.error = None;
        let note = match (&ask.worktree, ask.creating) {
            (Some(_), _) => "Creating worktree…",
            (None, true) => "Creating folder…",
            (None, false) => "Checking folder…",
        };
        match Job::start(st.wake_fn(), move |cancel, _| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check_folder_with(ask, cancel, create_dir, is_dir, is_creatable)
            }))
            .unwrap_or(FolderOutcome::Missing)
        }) {
            Ok(job) => self.checking = Some(FolderCheck { note, job }),
            Err(e) => self.launch_error = Some(format!("Could not check the folder: {e}")),
        }
    }

    pub(super) fn click(&mut self, st: &mut AppState, now: Instant, id: u32) -> bool {
        if let Some(keep) = self.terminal_click(st, id) {
            return keep;
        }
        self.sync_defaults(st);
        if let Some(kind) = Kind::ALL.into_iter().find(|kind| kind.id() == id) {
            self.set_kind(kind);
            return true;
        }
        match id {
            CANCEL => return false,
            OK if self.kind == Kind::Native && self.native.list.is_empty() => {
                // `dialogs::click` parks this picker while Settings is open.
                st.dialog = Some(super::settings_page(st, Some(super::NATIVE_AGENT)));
                return true;
            }
            OK if self.folder_unused() => {
                self.cancel_check();
                self.cancel_browse();
                // Nothing is checked or created: the desktop app chooses the folder.
                if let Some((slug, _)) = self.accounts.get(self.account) {
                    st.new_session_with_options(now, App::Desktop, slug, &st.source.home(), false, None);
                }
                return false;
            }
            OK if self.checking.is_some() => return true,
            OK => {
                self.cancel_browse();
                self.launch_error = None;
                if st.source.is_demo() {
                    match folder_from_text(self.field.text(), self.base.as_deref(), |path| {
                        path == st.source.home() || st.all_groups.iter().any(|g| g.cwd == path)
                    }) {
                        Ok(cwd) => {
                            return self.launch(st, now, &cwd);
                        }
                        Err(error) => {
                            self.error = Some(error);
                            self.focus = FOLDER;
                        }
                    }
                } else {
                    let trimmed = self.field.text().trim();
                    let explicit_full = Path::new(trimmed).is_absolute();
                    let path = match resolve_folder(self.field.text(), self.base.as_deref()) {
                        Ok(path) => path,
                        Err(error) => {
                            self.error = Some(error);
                            self.focus = FOLDER;
                            return true;
                        }
                    };
                    let mut worktree = None;
                    if self.worktree_wanted() {
                        let Some((slug, _)) = self.accounts.get(self.account) else { return true };
                        // What refuses the start is said before Git makes anything.
                        if let Err(why) = st.source.new_session(&st.config, slug, App::Cli, &path) {
                            self.launch_error = Some(why.to_string());
                            return true;
                        }
                        let id = crate::opencode_chat::new_session_id();
                        worktree = Some(format!("claude-{}", &id[id.len() - 6..]));
                    }
                    let creating = self.create.take().is_some_and(|c| c == path);
                    self.start_check_with(
                        st,
                        FolderAsk { path, creating, explicit_full, worktree },
                        |p| std::fs::create_dir_all(p),
                        Path::is_dir,
                        creatable,
                    );
                }
            }
            FIELD => self.focus = FOLDER,
            BROWSE => {
                self.focus = BROWSE_FOCUS;
                self.cancel_check();
                if !st.source.is_demo() && self.browsing.is_none() && !mdshared_ui::platform::dialog_open() {
                    match self.current_folder().or_else(|| self.base.clone()) {
                        Some(candidate) => self.start_browse_probe_with(st, candidate, Path::is_dir),
                        None => st.open_folder_picker(None),
                    }
                }
            }
            PREVIOUS | NEXT => {
                self.focus = ACCOUNT;
                self.step_account(id == NEXT);
            }
            CLI | DESKTOP => {
                self.focus = APP;
                self.set_app(if id == CLI || self.desktop_missing { App::Cli } else { App::Desktop });
            }
            JSON_BOX if self.json_enabled() => {
                self.focus = JSON;
                self.toggle_json();
            }
            WORKTREE_BOX if self.kind == Kind::Claude && !self.folder_unused() => {
                self.focus = WORKTREE;
                self.cancel_check();
                self.worktree = !self.worktree;
            }
            id if id >= ROW => self.pick(st, (id - ROW) as usize),
            _ => {}
        }
        true
    }

    /// Puts the listed folder at `index` into the field, with its folder default.
    fn pick(&mut self, st: &AppState, index: usize) {
        let Some(folder) = self.list.folder(index).map(|f| f.path.clone()) else { return };
        self.cancel_check();
        self.cancel_browse();
        self.base = folder.is_absolute().then(|| clean(&folder));
        self.field.set_text(&folder.to_string_lossy());
        self.list.highlight = None;
        self.error = None;
        self.create = None;
        self.focus = FOLDER;
        self.sync_defaults(st);
    }

    /// The field's text was edited: it filters the list.
    fn typed(&mut self, st: &AppState) {
        self.cancel_check();
        self.cancel_browse();
        self.error = None;
        self.launch_error = None;
        self.create = None;
        self.focus = FOLDER;
        self.list.filter(self.field.text());
        self.sync_defaults(st);
    }

    fn tab(&mut self, back: bool) {
        if self.terminal_tab(back) {
            return;
        }
        let mut stops = vec![FOLDER, BROWSE_FOCUS, KIND];
        if self.kind == Kind::Claude || self.kind == Kind::Native && !self.native.list.is_empty() {
            stops.push(ACCOUNT);
        }
        if self.kind == Kind::Claude {
            stops.push(APP);
            if self.json_enabled() {
                stops.push(JSON);
            }
            if !self.folder_unused() {
                stops.push(WORKTREE);
            }
        }
        stops.extend([CLOSE, START]);
        let current = if self.focus == LIST { FOLDER } else { self.focus };
        let i = stops.iter().position(|&s| s == current).unwrap_or(0);
        self.focus = stops[(i + if back { stops.len() - 1 } else { 1 }) % stops.len()];
    }

    pub(super) fn key_action(&self, key: &KeyName) -> Option<u32> {
        if !matches!(key, KeyName::Enter | KeyName::Space) {
            return None;
        }
        if let Some(id) = self.terminal_default_action() {
            return Some(id);
        }
        match self.focus {
            BROWSE_FOCUS => Some(BROWSE),
            JSON if self.json_enabled() => Some(JSON_BOX),
            WORKTREE => Some(WORKTREE_BOX),
            CLOSE => Some(CANCEL),
            START => Some(OK),
            _ => None,
        }
    }

    /// True when the key was used up. Otherwise Enter and Escape go on through the common dialog
    /// routes to Start and Cancel.
    pub(super) fn key(&mut self, st: &AppState, key: &KeyName, mods: Mods, text: Option<&str>) -> bool {
        if self.terminal_key(key) {
            return true;
        }
        let listing = matches!(self.focus, FOLDER | LIST);
        match key {
            KeyName::Escape => return false,
            KeyName::Enter => {
                let Some(index) = self.list.highlight.filter(|_| listing) else { return false };
                self.pick(st, index);
            }
            KeyName::Tab => self.tab(mods.shift),
            KeyName::Left | KeyName::Up | KeyName::Right | KeyName::Down if self.focus == KIND => {
                let step = if matches!(key, KeyName::Left | KeyName::Up) { 2 } else { 1 };
                self.set_kind(Kind::ALL[(self.kind as usize + step) % Kind::ALL.len()]);
            }
            KeyName::Left | KeyName::Up if self.focus == ACCOUNT => self.step_account(false),
            KeyName::Right | KeyName::Down if self.focus == ACCOUNT => self.step_account(true),
            KeyName::Left | KeyName::Up if self.focus == APP => self.set_app(App::Cli),
            KeyName::Right | KeyName::Down if self.focus == APP && !self.desktop_missing => self.set_app(App::Desktop),
            KeyName::Space if self.focus == JSON && self.json_enabled() => self.toggle_json(),
            KeyName::Up | KeyName::Down | KeyName::PageUp | KeyName::PageDown if listing => {
                if self.list.step(key) {
                    self.focus = LIST;
                }
            }
            // In the field these two move the caret.
            KeyName::Home | KeyName::End if self.focus == LIST => {
                self.list.step(key);
            }
            _ if listing => match self.field.handle_key(key, mods, text, true) {
                Some(true) => self.typed(st),
                // The caret moved: the keyboard is in the field again.
                Some(false) => self.focus = FOLDER,
                None => return false,
            },
            _ => return false,
        }
        true
    }

    pub(super) fn wheel(&mut self, dy: f32) {
        if !self.editing_terminal_default() {
            self.list.wheel(dy);
        }
    }

    pub(crate) fn field_parts(&mut self) -> (&mut TextField, Option<FieldHit>) {
        (&mut self.field, self.hit)
    }

    /// A folder chosen in the system's folder picker.
    pub(crate) fn picked(&mut self, st: &AppState, folder: &Path) {
        self.cancel_check();
        self.cancel_browse();
        self.base = folder.is_absolute().then(|| clean(folder));
        self.field.set_text(&folder.to_string_lossy());
        self.field.select_all();
        self.list.highlight = None;
        self.error = None;
        self.create = None;
        self.focus = FOLDER;
        self.sync_defaults(st);
    }

    pub(crate) fn focus_folder(&mut self) {
        self.focus = FOLDER;
    }

    /// The folder box has the keyboard.
    pub(crate) fn folder_focused(&self) -> bool {
        self.focus == FOLDER
    }

    /// The folder changed other than by typing (the right-click menu).
    pub(crate) fn edited(&mut self, st: &AppState) {
        self.typed(st);
    }

    pub(super) fn text_input(&mut self, st: &AppState, text: &str) {
        if matches!(self.focus, FOLDER | LIST) && self.field.insert(text) {
            self.typed(st);
        }
    }
}

#[cfg(test)]
#[path = "newsession/tests.rs"]
mod tests;
