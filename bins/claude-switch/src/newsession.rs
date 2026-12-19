//! The folder, account and app picker for a new session.

use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::App;
use claude_switch_core::config::ChatEngine;
use claude_switch_core::sessions::folder_key;
use mdshared_app::job::{Cancel, Job};
use mdshared_ui::check::{TICK, Tick, draw_tick};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};
use mdshared_ui::textfield::{FieldColors, FieldHit, TextField};

use super::{CANCEL, Dialog, Draw, FIELD, OK};
use crate::folder_defaults::{CLI, DESKTOP, draw_app};
use crate::recent_folders::clean;
use crate::state::{AppState, PollJob, Target, poll_job};

#[path = "newsession/list.rs"]
mod list;
use list::List;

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

/// A picker for a folder only: the program its tab runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FolderOnly {
    OpenCode,
    Codex,
    /// The native agent (`native_chat_tab`, shown with `--native-agent`).
    Native,
}

impl FolderOnly {
    fn title(self) -> &'static str {
        match self {
            Self::OpenCode => "New OpenCode tab",
            Self::Codex => "New Codex tab",
            Self::Native => "New native agent tab",
        }
    }

    fn note(self, opencode_chat: bool) -> &'static str {
        match self {
            Self::OpenCode if opencode_chat => "Switch's own chat for OpenCode. Not a Claude session.",
            Self::OpenCode => "Your own OpenCode setup, in a terminal tab. Not a Claude session.",
            Self::Codex => "Your own Codex CLI setup, in a terminal tab. Not a Claude session.",
            Self::Native => "Switch's own agent, through your gateway. Not a Claude Code session.",
        }
    }
}

struct FolderCheck {
    creating: bool,
    job: Job<FolderOutcome>,
}

enum FolderOutcome {
    Ready(PathBuf),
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
    /// "New OpenCode tab" or "New Codex tab": the folder only; neither has a Claude account or app.
    folder_only: Option<FolderOnly>,
    /// Whether Settings › OpenCode opens new OpenCode tabs in Switch's own chat.
    opencode_chat: bool,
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
        let folder = picker.list.folder(id.checked_sub(ROW)? as usize)?;
        Some(folder.path.to_string_lossy().into_owned())
    }

    fn folder_list(&mut self) -> Option<&mut List> {
        match &mut self.dialog {
            Some(Dialog::NewSession(picker)) => Some(&mut picker.list),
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
            Some(Dialog::NewSession(picker)) => picker.list.scroll_deadline(),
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
        let mut changed = false;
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
                picker.launch(self, now, &cwd);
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
                self.error("Could not create the folder", format!("{}: {err}", path.display()));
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
}

fn check_folder_with(
    ask: FolderAsk,
    cancel: &Cancel,
    create_dir: impl FnOnce(&Path) -> std::io::Result<()>,
    is_dir: impl FnOnce(&Path) -> bool,
    is_creatable: impl FnOnce(&Path) -> bool,
) -> FolderOutcome {
    let FolderAsk { path, creating, explicit_full } = ask;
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
        return FolderOutcome::Ready(path);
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
            folder_only: None,
            opencode_chat: st.config.opencode_chat,
            create: None,
            checking: None,
            browsing: None,
            json_offered: st.config.chat.engine() == ChatEngine::Terminal,
            json: false,
            desktop_missing: st.desktop_missing(),
            remembered: false,
        };
        picker.sync_defaults(st);
        picker
    }

    /// The picker for a folder only, starting an OpenCode or a Codex tab.
    pub(crate) fn folder_only(st: &AppState, kind: FolderOnly) -> Self {
        let mut picker = Self::new(st);
        picker.folder_only = Some(kind);
        picker.json_offered = false;
        picker
    }

    /// The cleaned absolute folder the current field text refers to, using `self.base` for
    /// relative input so defaults, list selection, Browse and Start all see the same path.
    fn current_folder(&self) -> Option<PathBuf> {
        resolve_folder(self.field.text(), self.base.as_deref()).ok()
    }

    fn sync_defaults(&mut self, st: &AppState) {
        let resolved = self.current_folder();
        let cwd = resolved.as_deref().unwrap_or_else(|| Path::new(self.field.text().trim()));
        let key = folder_key(cwd);
        if self.folder_key.as_ref() != Some(&key) {
            let (slug, app) = st.folder_open(cwd, App::Cli);
            self.account = self.accounts.iter().position(|(a, _)| a == slug).unwrap_or(0);
            // A Desktop default is not applied here: a new session in the desktop app has no
            // folder, so the folder cannot choose it.
            if app == App::Cli {
                self.app = App::Cli;
            }
            self.remembered = st.marks.folder_default(&key).is_some_and(|(a, _)| a == slug);
            self.folder_key = Some(key);
        }
    }

    pub(super) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let pal = d.pal;
        // The card without the list's rows: the fields, the list's label and gap, the footer.
        let fixed = if self.folder_only.is_some() { 132.0 } else { 216.0 } + 28.0 + DIALOG_FOOTER;
        let list_height = self.list.height(h - 48.0 - fixed);
        let card = dialog_card(600.0, fixed + list_height, w, h);
        let footer = d.card(p, card);
        d.title(p, card, self.folder_only.map_or("New session", FolderOnly::title));
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;

        let fr = Rect::new(x, card.y + 64.0, width - BROWSE_W - 8.0, 32.0);
        // The desktop app asks for its own folder: the field stays usable and Start ignores it.
        let unused = self.folder_unused();
        let label = if unused { "Folder · not used: the desktop app asks for its own" } else { "Folder" };
        p.text(Face::Ui, 12.0, x, fr.y - 9.0, label, pal.muted, width);
        d.button(p, Rect::new(fr.right() + 8.0, fr.y, BROWSE_W, 32.0), "Browse…", false, BROWSE);
        let typing = self.focus == FOLDER;
        p.frame(fr, 5.0, pal.field, if typing { pal.accent } else { pal.line });
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        let placeholder = "Folder path, or type to filter the list";
        self.field.draw(p, fr.inset(8.0), Face::Ui, 13.0, &colors, placeholder, typing, true);
        self.hit = crate::fieldmouse::hit(p, fr.inset(8.0), 13.0);
        d.hits.push((fr, Target::Dialog(FIELD)));
        if let Some(error) = self.error.filter(|_| !unused) {
            p.text(Face::Ui, 12.0, x, fr.bottom() + 10.0, error, pal.danger, width);
        } else if let Some(check) = self.checking.as_ref().filter(|_| !unused) {
            let note = if check.creating { "Creating folder…" } else { "Checking folder…" };
            p.text(Face::Ui, 12.0, x, fr.bottom() + 10.0, note, pal.muted, width);
        }

        let mut y = card.y + 118.0;
        p.text(Face::Ui, 12.0, x, y + 6.0, "Recent folders", pal.muted, width);
        if let Some(count) = self.list.count() {
            p.text_right(Face::Ui, 12.0, x + width, y + 6.0, &count, pal.muted);
        }
        y += 18.0;
        let chosen = self
            .current_folder()
            .map_or_else(|| folder_key(&clean(Path::new(self.field.text().trim()))), |p| folder_key(&p));
        self.list.draw(d, p, Rect::new(x, y, width, list_height), &chosen, self.focus == LIST);
        if unused {
            // The folder is not used for Desktop: the list is quiet.
            p.rbox_a(Rect::new(x - 1.0, y - 1.0, width + 2.0, list_height + 2.0), 5.0, pal.popup, 0.6);
        }
        y += list_height + 10.0;
        if let Some(kind) = self.folder_only {
            p.text(Face::Ui, 12.0, x, y + 8.0, kind.note(self.opencode_chat), pal.muted, width);
            d.footer(p, footer, &[("Start", true, OK), ("Cancel", false, CANCEL)]);
            return;
        }

        p.text(Face::Ui, 12.0, x, y + 16.0, "Account", pal.muted, 67.0);
        let r = Rect::new(x + 70.0, y, width - 70.0, 32.0);
        p.frame(r, 5.0, pal.field, if self.focus == ACCOUNT { pal.accent } else { pal.line });
        if let Some((_, name)) = self.accounts.get(self.account) {
            let inset = if self.accounts.len() > 1 { 44.0 } else { 8.0 };
            let room = r.w - 2.0 * inset;
            p.text(Face::Ui, 13.0, r.x + inset, r.cy(), name, pal.text, room);
            if self.remembered {
                let nx = r.x + inset + p.measure(Face::Ui, 13.0, name).min(room);
                let note = " · remembered for this folder";
                p.text(Face::Ui, 12.0, nx, r.cy(), note, pal.muted, (r.x + inset + room - nx).max(0.0));
            }
        }
        if self.accounts.len() > 1 {
            d.button(p, Rect::new(r.x + 2.0, y + 2.0, 34.0, 28.0), "‹", false, PREVIOUS);
            d.button(p, Rect::new(r.right() - 36.0, y + 2.0, 34.0, 28.0), "›", false, NEXT);
        }
        p.text(Face::Ui, 12.0, x, y + 58.0, "App", pal.muted, 67.0);
        let r = Rect::new(x + 70.0, y + 42.0, width - 70.0, 32.0);
        draw_app(d, p, r, self.app, self.desktop_missing);
        if self.focus == APP {
            mdshared_ui::focus::draw_ring(p, &pal, r, 5.0);
        }
        let buttons = [("Start", true, OK), ("Cancel", false, CANCEL)];
        d.footer(p, footer, &buttons);
        if self.json_offered {
            // On the footer's left, beside Start: it changes how Start starts, and it costs the
            // list no row in a low window.
            let layout = super::footer_layout(p, footer, &buttons, &[]);
            let start = layout.right.iter().map(|&(x, _)| x).fold(footer.right(), f32::min);
            let row = Rect::new(x, footer.y + (DIALOG_FOOTER - 32.0) / 2.0, (start - 24.0 - x).max(0.0), 32.0);
            self.draw_json_box(d, p, row);
        }
    }

    /// Desktop is chosen: it asks for its own folder, so the field is not used.
    fn folder_unused(&self) -> bool {
        self.folder_only.is_none() && self.app == App::Desktop
    }

    /// The tick can be changed: offered, and the app is the CLI (JSON mode is Claude Code's CLI).
    fn json_enabled(&self) -> bool {
        self.json_offered && self.app == App::Cli
    }

    /// Start opens the new session in JSON mode.
    fn json_wanted(&self) -> bool {
        self.json && self.json_enabled()
    }

    /// "Open in JSON mode", in the footer; quiet and out of the hits and the Tab order while the app
    /// is Desktop.
    fn draw_json_box(&self, d: &mut Draw<'_>, p: &mut Painter, row: Rect) {
        let pal = d.pal;
        let enabled = self.json_enabled();
        let tick = if enabled { Tick::new(self.json) } else { Tick::disabled(self.json) };
        let tick = if self.focus == JSON { tick.with_focus() } else { tick };
        draw_tick(p, &pal, Rect::new(row.x, row.cy() - TICK / 2.0, TICK, TICK), tick);
        let label = "Open in JSON mode";
        let note = if enabled { "for this opening only" } else { "CLI only" };
        let room = row.w - TICK - 8.0;
        let w = p.measure(Face::Ui, 13.0, label).min(room);
        let text_x = row.x + TICK + 8.0;
        p.text(Face::Ui, 13.0, text_x, row.cy(), label, if enabled { pal.text } else { pal.muted }, room);
        let note_x = text_x + w + 10.0;
        p.text(Face::Ui, 12.0, note_x, row.cy(), note, pal.muted, (row.right() - note_x).max(0.0));
        if enabled {
            d.hits.push((Rect::new(row.x, row.y, TICK + 8.0 + w, row.h), Target::Dialog(JSON_BOX)));
        }
    }

    fn step_account(&mut self, forward: bool) {
        let n = self.accounts.len();
        if n > 1 {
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

    fn cancel_check(&mut self) {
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
            Err(e) => st.error("Could not browse for a folder", e.to_string()),
        }
    }

    fn launch(&self, st: &mut AppState, now: Instant, cwd: &Path) {
        if self.folder_only == Some(FolderOnly::OpenCode) {
            let res = if st.config.opencode_chat {
                st.open_opencode_chat_tab(
                    crate::opencode_chat::types::Attach { folder: cwd.to_owned(), ..Default::default() },
                    None,
                )
            } else {
                st.open_opencode_tab(cwd, crate::opencode_tab::Start::Fresh)
            };
            if let Err(e) = res {
                st.error("Could not open OpenCode", e);
            }
        } else if self.folder_only == Some(FolderOnly::Native) {
            if let Err(e) = st.open_native_agent_tab(cwd, None, None) {
                st.error("Could not open the native agent", e);
            }
        } else if self.folder_only == Some(FolderOnly::Codex) {
            if let Err(e) = st.open_codex_tab(cwd, None) {
                st.error("Could not open Codex", e);
            }
        } else if let Some((slug, _)) = self.accounts.get(self.account) {
            st.new_session_now(now, self.app, slug, cwd, self.json_wanted());
        }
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
        let creating = ask.creating;
        match Job::start(st.wake_fn(), move |cancel, _| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check_folder_with(ask, cancel, create_dir, is_dir, is_creatable)
            }))
            .unwrap_or(FolderOutcome::Missing)
        }) {
            Ok(job) => self.checking = Some(FolderCheck { creating, job }),
            Err(e) => st.error("Could not check the folder", e.to_string()),
        }
    }

    pub(super) fn click(&mut self, st: &mut AppState, now: Instant, id: u32) -> bool {
        self.sync_defaults(st);
        match id {
            CANCEL => return false,
            OK if self.folder_unused() => {
                self.cancel_check();
                self.cancel_browse();
                // Nothing is checked or created: the desktop app chooses the folder.
                if let Some((slug, _)) = self.accounts.get(self.account) {
                    st.new_session_now(now, App::Desktop, slug, &st.source.home(), false);
                }
                return false;
            }
            OK if self.checking.is_some() => return true,
            OK => {
                self.cancel_browse();
                if st.source.is_demo() {
                    match folder_from_text(self.field.text(), self.base.as_deref(), |path| {
                        path == st.source.home() || st.all_groups.iter().any(|g| g.cwd == path)
                    }) {
                        Ok(cwd) => {
                            self.launch(st, now, &cwd);
                            return false;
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
                    let creating = self.create.take().is_some_and(|c| c == path);
                    self.start_check_with(
                        st,
                        FolderAsk { path, creating, explicit_full },
                        |p| std::fs::create_dir_all(p),
                        Path::is_dir,
                        creatable,
                    );
                }
            }
            FIELD => self.focus = FOLDER,
            BROWSE => {
                self.focus = FOLDER;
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
        self.create = None;
        self.focus = FOLDER;
        self.list.filter(self.field.text());
        self.sync_defaults(st);
    }

    /// The stops in order: the folder (with its list), the account, the app, and "Open in JSON
    /// mode" while it can be changed.
    fn tab(&mut self, back: bool) {
        let json = self.json_enabled();
        self.focus = match (self.focus, back) {
            _ if self.folder_only.is_some() => FOLDER,
            (LIST, true) => FOLDER,
            (FOLDER | LIST, false) | (APP, true) => ACCOUNT,
            (ACCOUNT, false) | (JSON, true) => APP,
            (FOLDER, true) if json => JSON,
            (FOLDER, true) => APP,
            (APP, false) if json => JSON,
            _ => FOLDER,
        };
    }

    /// True when the key was used up. Otherwise Enter and Escape go on through the common dialog
    /// routes to Start and Cancel.
    pub(super) fn key(&mut self, st: &AppState, key: &KeyName, mods: Mods, text: Option<&str>) -> bool {
        let listing = matches!(self.focus, FOLDER | LIST);
        match key {
            KeyName::Escape => return false,
            KeyName::Enter => {
                let Some(index) = self.list.highlight.filter(|_| listing) else { return false };
                self.pick(st, index);
            }
            KeyName::Tab => self.tab(mods.shift),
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
        self.list.wheel(dy);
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
