//! The folder, account and app picker for a new session.

use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::App;
use claude_switch_core::config::ChatEngine;
use claude_switch_core::sessions::folder_key;
use mdshared_app::job::{Cancel, Job};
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
    kind: Kind,
    models: Vec<(String, String)>,
    model: usize,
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
            kind: Kind::Claude,
            models: crate::native_chat_tab::endpoint_choices(&st.config.native_agent.endpoints, None),
            model: 0,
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
        self.models = crate::native_chat_tab::endpoint_choices(&st.config.native_agent.endpoints, None);
        self.model = self.model.min(self.models.len().saturating_sub(1));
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
        if self.terminal.is_some() {
            self.draw_terminal(d, p, w, h);
            return;
        }
        let wide = w >= 600.0;
        let claude = self.kind == Kind::Claude;
        let options_h = if claude { 224.0 } else { 122.0 };
        // At narrow widths the folder and kind stack. Reserve their controls before giving
        // the recent list its rows, so the footer stays reachable in a short window.
        let compact = !wide && h < 505.0;
        let pitch = if compact { 31.0 } else { 41.0 };
        let button_h = pitch - 6.0;
        let options_h = if compact { options_h - if claude { 52.0 } else { 22.0 } } else { options_h };
        let folder_h = 62.0 + button_h;
        let available = h - 34.0 - 58.0 - DIALOG_FOOTER;
        let list_height = self.list.height(available - folder_h - if wide { 0.0 } else { options_h + 12.0 });
        let body_h =
            if wide { (folder_h + list_height).max(options_h) } else { folder_h + list_height + 12.0 + options_h };
        let card = dialog_card(680.0, 58.0 + body_h + DIALOG_FOOTER, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "New session");
        let x = card.x + DIALOG_PAD;
        let content_w = card.w - 2.0 * DIALOG_PAD;
        let width = if wide { (content_w - 24.0) / 2.0 } else { content_w };
        let top = card.y + 59.0;
        self.draw_folder(d, p, Rect::new(x, top, width, button_h), list_height);
        let (ox, oy) = if wide { (x + width + 24.0, top) } else { (x, top + folder_h + list_height + 12.0) };
        self.draw_options(d, p, Rect::new(ox, oy, width, button_h), pitch);
        let label = if self.kind == Kind::Native && self.models.is_empty() {
            "Set up endpoint…"
        } else if self.checking.is_some() {
            "Checking…"
        } else if self.create.is_some() && !self.folder_unused() {
            "Create and start"
        } else {
            "Start session"
        };
        let buttons = [(label, true, OK), ("Cancel", false, CANCEL)];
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

    fn draw_folder(&mut self, d: &mut Draw<'_>, p: &mut Painter, row: Rect, list_height: f32) {
        let pal = d.pal;
        let unused = self.folder_unused();
        let label = if unused { "Folder · Desktop asks for its own" } else { "Folder" };
        p.text(Face::Ui, 12.0, row.x, row.y - 11.0, label, pal.muted, row.w);
        let fr = Rect::new(row.x, row.y, row.w - BROWSE_W - 6.0, row.h);
        d.button(p, Rect::new(fr.right() + 6.0, fr.y, BROWSE_W, fr.h), "Browse…", false, BROWSE);
        if self.focus == BROWSE_FOCUS {
            mdshared_ui::focus::draw_ring(p, &pal, Rect::new(fr.right() + 6.0, fr.y, BROWSE_W, fr.h), 5.0);
        }
        let typing = self.focus == FOLDER;
        p.frame(fr, 5.0, pal.field, if typing { pal.accent } else { pal.line });
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        self.field.draw(p, fr.inset(7.0), Face::Ui, 13.0, &colors, "Search recent folders…", typing, true);
        self.hit = crate::fieldmouse::hit(p, fr.inset(7.0), 13.0);
        d.hits.push((fr, Target::Dialog(FIELD)));
        let y = fr.bottom() + 17.0;
        if let Some(error) = self.launch_error.as_deref().or(self.error) {
            p.text(Face::Ui, 12.0, row.x, y, error, pal.danger, row.w);
        } else if let Some(check) = &self.checking {
            let note = if check.creating { "Creating folder…" } else { "Checking folder…" };
            p.text(Face::Ui, 12.0, row.x, y, note, pal.muted, row.w);
        } else {
            p.text(Face::Ui, 12.0, row.x, y, "Recent folders", pal.muted, row.w);
            if let Some(count) = self.list.count() {
                p.text_right(Face::Ui, 12.0, row.right(), y, &count, pal.muted);
            }
        }
        let chosen = self.current_folder().map_or_else(String::new, |p| folder_key(&p));
        self.list.draw(d, p, Rect::new(row.x, y + 11.0, row.w, list_height), &chosen, self.focus == LIST);
    }

    fn draw_options(&self, d: &mut Draw<'_>, p: &mut Painter, mut row: Rect, pitch: f32) {
        let pal = d.pal;
        p.text(Face::Ui, 12.0, row.x, row.y - 11.0, "Session kind", pal.muted, row.w);
        let third = (row.w - 12.0) / 3.0;
        for (i, kind) in Kind::ALL.into_iter().enumerate() {
            let r = Rect::new(row.x + i as f32 * (third + 6.0), row.y, third, row.h);
            self.choice_button(d, p, r, kind.label(), self.kind == kind, kind.id(), KIND);
        }
        row.y += pitch + 15.0;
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
                    mdshared_ui::gfx::Wrap::Words,
                );
                return;
            }
            Kind::Native if self.models.is_empty() => {
                p.paragraph_wrapped(
                    Face::Ui,
                    12.0,
                    row.x,
                    row.y - 12.0,
                    row.w,
                    "Add an endpoint and read its models in Native tabs settings first.",
                    pal.muted,
                    mdshared_ui::gfx::Wrap::Words,
                );
                return;
            }
            _ => {}
        }
        let (label, name, count) = if self.kind == Kind::Native {
            let (endpoint, model) = &self.models[self.model];
            ("Native model", format!("{model} · {endpoint}"), self.models.len())
        } else {
            let name = self.accounts.get(self.account).map_or("No account", |(_, name)| name);
            (
                if self.remembered { "Claude account · remembered for this folder" } else { "Claude account" },
                name.to_owned(),
                self.accounts.len(),
            )
        };
        p.text(Face::Ui, 12.0, row.x, row.y - 11.0, label, pal.muted, row.w);
        p.frame(row, 5.0, pal.field, if self.focus == ACCOUNT { pal.accent } else { pal.line });
        p.text_center(
            Face::Semibold,
            13.0,
            Rect::new(row.x + 39.0, row.y, (row.w - 78.0).max(1.0), row.h),
            &name,
            pal.text,
        );
        if count > 1 {
            d.button(p, Rect::new(row.x + 2.0, row.y + 2.0, 33.0, row.h - 4.0), "‹", false, PREVIOUS);
            d.button(p, Rect::new(row.right() - 35.0, row.y + 2.0, 33.0, row.h - 4.0), "›", false, NEXT);
        }
        if self.kind != Kind::Claude {
            return;
        }
        row.y += pitch;
        draw_app(d, p, row, self.app, self.desktop_missing);
        if self.focus == APP {
            mdshared_ui::focus::draw_ring(p, &pal, row, 5.0);
        }
        if self.json_enabled() {
            row.y += pitch;
            self.choice_button(d, p, row, "Open in JSON mode", self.json, JSON_BOX, JSON);
        }
        if !self.folder_unused() {
            row.y += pitch;
            self.choice_button(d, p, row, "Use a new worktree", self.worktree, WORKTREE_BOX, WORKTREE);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn choice_button(&self, d: &mut Draw<'_>, p: &mut Painter, r: Rect, label: &str, chosen: bool, id: u32, stop: u8) {
        d.button(p, r, label, false, id);
        if chosen {
            p.frame(r, 5.0, d.pal.selection, d.pal.accent);
            p.text_center(Face::Semibold, 13.0, r.inset(4.0), label, d.pal.text);
        }
        if self.focus == stop && (stop != KIND || chosen) {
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

    fn json_wanted(&self) -> bool {
        self.json && self.json_enabled()
    }

    fn step_account(&mut self, forward: bool) {
        let n = if self.kind == Kind::Native { self.models.len() } else { self.accounts.len() };
        if n > 1 {
            if self.kind == Kind::Native {
                self.cancel_check();
                self.model = (self.model + if forward { 1 } else { n - 1 }) % n;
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
            Err(e) => self.launch_error = Some(format!("Could not browse for a folder: {e}")),
        }
    }

    fn launch(&mut self, st: &mut AppState, now: Instant, cwd: &Path) -> bool {
        if self.terminal.is_some() {
            return self.start_terminal(st, now, cwd);
        }
        let result = match self.kind {
            Kind::Native => {
                let Some((endpoint, model)) = self.models.get(self.model).cloned() else { return true };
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
                st.new_session_with_options(now, self.app, slug, cwd, self.json_wanted(), self.worktree);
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
        let creating = ask.creating;
        match Job::start(st.wake_fn(), move |cancel, _| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check_folder_with(ask, cancel, create_dir, is_dir, is_creatable)
            }))
            .unwrap_or(FolderOutcome::Missing)
        }) {
            Ok(job) => self.checking = Some(FolderCheck { creating, job }),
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
            OK if self.kind == Kind::Native && self.models.is_empty() => {
                // `dialogs::click` parks this picker while Settings is open.
                st.dialog = Some(super::settings_page(st, Some(super::NATIVE_AGENT)));
                return true;
            }
            OK if self.folder_unused() => {
                self.cancel_check();
                self.cancel_browse();
                // Nothing is checked or created: the desktop app chooses the folder.
                if let Some((slug, _)) = self.accounts.get(self.account) {
                    st.new_session_with_options(now, App::Desktop, slug, &st.source.home(), false, false);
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
        if self.kind == Kind::Claude || self.kind == Kind::Native && !self.models.is_empty() {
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
