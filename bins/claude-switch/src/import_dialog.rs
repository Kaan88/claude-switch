//! "Import sessions…": a Claude folder copied from elsewhere (a `.claude` folder or its
//! `projects` folder) is listed with the main window's scan, names and search; each ticked
//! session is handed over through the Hand over dialog into a folder on this machine, its old
//! paths given to the summary and fixed in the note afterwards (`claude_switch_core::import`,
//! docs/LINUX-PORT.md). Nothing is written inside the picked folder, and nothing of it but the
//! transcripts is read.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use claude_switch_core::Session;
use claude_switch_core::import::{self, Pair};
use claude_switch_core::sessions::folder_name;
use mdshared_ui::check::{TICK, Tick, draw_tick};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};
use mdshared_ui::textfield::{FieldColors, FieldHit, TextField};

use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::list::model::{self, SessionFields};
use crate::state::{AppState, Target};

pub const COMMAND: u32 = 250;
pub const LABEL: &str = "Import sessions…";
/// The two fields: the Claude folder and the search while picking; the new folder and the new
/// home while giving the paths.
pub const FIELD_A: u32 = 40;
pub const FIELD_B: u32 = 41;
const BROWSE_A: u32 = 42;
const BROWSE_B: u32 = 43;
const BACK: u32 = 44;
/// A listed session's row is `ROW` plus its place in the shown list.
const ROW: u32 = 1000;
const ROW_H: f32 = 46.0;
const BROWSE_W: f32 = 84.0;
const LIST: u8 = 2;

/// One old project folder of the ticked sessions, asked once.
struct OldFolder {
    old: String,
    sessions: Vec<usize>,
    home: Option<Pair>,
    new_folder: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Pick,
    /// The paths of `folders[i]`.
    Paths(usize),
}

pub struct ImportDialog {
    fields: [TextField; 2],
    hits: [Option<FieldHit>; 2],
    focus: u8,
    phase: Phase,
    /// The search text while the paths are shown.
    search: String,
    /// The folder text while the paths are shown.
    root_text: String,
    root: Option<PathBuf>,
    sessions: Vec<Session>,
    /// `sessions` the search shows, best first.
    shown: Vec<usize>,
    picked: BTreeSet<usize>,
    highlight: Option<usize>,
    scroll: usize,
    rows_in_view: usize,
    message: Option<(String, bool)>,
    folders: Vec<OldFolder>,
    /// Which field the system's folder picker answers.
    browsing: u8,
}

/// One session to hand over into this machine: the transcript (its `cwd` the new folder) and
/// its path pairs, the project folder's first.
pub struct Queued {
    pub session: Session,
    pub pairs: Vec<Pair>,
}

impl AppState {
    pub fn ask_import(&mut self) {
        let mut d = Box::new(ImportDialog::new());
        // The folder imported from last time, read again.
        if !self.config.import_folder.is_empty() {
            d.fields[0].set_text(&self.config.import_folder);
            d.read(self);
        }
        self.dialog = Some(Dialog::Import(d));
    }

    /// A folder from the system's picker, for an open Import dialog.
    pub fn import_folder_picked(&mut self, folder: &Path) {
        if let Some(Dialog::Import(mut d)) = self.dialog.take_if(|d| matches!(d, Dialog::Import(_))) {
            let at = d.browsing as usize;
            d.fields[at].set_text(&folder.to_string_lossy());
            d.focus = d.browsing;
            if d.phase == Phase::Pick && at == 0 {
                d.read(self);
            }
            self.dialog = Some(Dialog::Import(d));
        }
    }

    /// Opens the Hand over dialog of the next imported session when nothing is over the window.
    /// True when one opened.
    pub(crate) fn open_next_import(&mut self) -> bool {
        if !self.nothing_over() {
            return false;
        }
        let Some(next) = self.compact.imports.pop_front() else { return false };
        let file = next.session.file.clone();
        self.ask_compact_for(next.session, None, false);
        match &mut self.dialog {
            // Only the dialog of this import takes its pairs: another session's (a review that
            // opened instead) is left as it is.
            Some(Dialog::Compact(d)) if d.session.file == file => {
                d.set_import(next.pairs, cfg!(windows));
                true
            }
            _ => false,
        }
    }
}

/// The folder a session goes into, made when it is not there yet. Nothing is made in the demo.
fn make_folder(folder: &Path, demo: bool) -> Result<(), String> {
    if demo || folder.is_dir() {
        return Ok(());
    }
    if !folder.is_absolute() {
        return Err("Give the folder's full path.".into());
    }
    if folder.exists() {
        return Err("That is a file, not a folder.".into());
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("Switch couldn\u{2019}t make the folder: {e}."))
}

fn field() -> TextField {
    crate::fieldmouse::undoable()
}

impl ImportDialog {
    fn new() -> Self {
        Self {
            fields: [field(), field()],
            hits: [None, None],
            focus: 0,
            phase: Phase::Pick,
            search: String::new(),
            root_text: String::new(),
            root: None,
            sessions: Vec::new(),
            shown: Vec::new(),
            picked: BTreeSet::new(),
            highlight: None,
            scroll: 0,
            rows_in_view: 8,
            message: None,
            folders: Vec::new(),
            browsing: 0,
        }
    }

    /// Reads the folder in the first field, when it is a Claude folder.
    fn read(&mut self, st: &AppState) {
        let text = self.fields[0].text().trim().to_owned();
        let picked = PathBuf::from(&text);
        if text.is_empty() {
            self.message = None;
            return;
        }
        if import::claude_dir(&picked).is_none() {
            self.message = Some(("Give a .claude folder or its projects folder.".into(), false));
            self.sessions.clear();
            self.picked.clear();
            self.root = None;
            self.filter();
            return;
        }
        if self.root.as_deref() == Some(picked.as_path()) {
            return;
        }
        match import::scan_folder(&picked, &st.config) {
            Ok(sessions) => {
                self.message = Some((format!("{} session(s)", sessions.len()), false));
                self.sessions = sessions;
                self.root = Some(picked);
            }
            Err(e) => {
                self.message = Some((e, true));
                self.sessions.clear();
                self.root = None;
            }
        }
        self.picked.clear();
        self.filter();
    }

    /// The shown sessions: the main window's search over their names, folders and prompts.
    fn filter(&mut self) {
        let query = self.fields[1].text();
        let folders: Vec<String> = self.sessions.iter().map(|s| folder_name(&s.cwd)).collect();
        self.shown = model::rank(
            query,
            self.sessions.iter().enumerate().map(|(i, s)| (i, SessionFields::new(s, None, &folders[i]))),
        );
        self.scroll = 0;
        self.highlight = None;
    }

    fn toggle(&mut self, at: usize) {
        if let Some(&i) = self.shown.get(at) {
            if !self.picked.remove(&i) {
                self.picked.insert(i);
            }
            self.highlight = Some(at);
        }
    }

    /// From the picked sessions to their old folders' paths.
    fn ask_paths(&mut self, st: &AppState) {
        // A copy of a session this computer has (a backup of this `.claude`): its id would name
        // the local one, and the handover would act on that (its tab, pin and links). It is
        // opened from the main list instead.
        if let Some(s) = self.picked.iter().map(|&i| &self.sessions[i]).find(|s| st.by_id.contains_key(&s.id)) {
            self.message = Some((
                format!(
                    "\u{201c}{}\u{201d} is already on this computer: untick it and open it from the list.",
                    s.title
                ),
                true,
            ));
            return;
        }
        let home = st.source.home();
        let mut folders: Vec<OldFolder> = Vec::new();
        for &i in &self.picked {
            let s = &self.sessions[i];
            let old = import::old_folder(&s.file).unwrap_or_else(|| s.cwd.to_string_lossy().into_owned());
            match folders.iter_mut().find(|f| f.old == old) {
                Some(f) => f.sessions.push(i),
                None => {
                    let (home, folder) = import::suggest(&old, &home);
                    let new_folder = folder.to_string_lossy().into_owned();
                    folders.push(OldFolder { old, sessions: vec![i], home, new_folder });
                }
            }
        }
        self.search = self.fields[1].text().to_owned();
        self.root_text = self.fields[0].text().to_owned();
        self.folders = folders;
        self.show_folder(0);
    }

    fn show_folder(&mut self, i: usize) {
        self.phase = Phase::Paths(i);
        let f = &self.folders[i];
        self.fields[0].set_text(&f.new_folder);
        self.fields[1].set_text(f.home.as_ref().map_or("", |h| h.new.as_str()));
        self.focus = 0;
        self.message = None;
    }

    /// Keeps what the fields say for the shown folder.
    fn store(&mut self) {
        if let Phase::Paths(i) = self.phase {
            let f = &mut self.folders[i];
            f.new_folder = self.fields[0].text().trim().to_owned();
            if let Some(home) = &mut f.home {
                home.new = self.fields[1].text().trim().to_owned();
            }
        }
    }

    fn back_to_pick(&mut self) {
        self.phase = Phase::Pick;
        self.fields[0].set_text(&self.root_text);
        self.fields[1].set_text(&self.search.clone());
        self.focus = LIST;
        self.message = Some((format!("{} session(s)", self.sessions.len()), false));
    }

    /// The handovers to make, or why not yet (and which folder to show).
    fn queue(&self, demo: bool) -> Result<Vec<Queued>, (usize, String)> {
        let mut out = Vec::new();
        for (k, f) in self.folders.iter().enumerate() {
            let folder = PathBuf::from(&f.new_folder);
            if f.new_folder.is_empty() || !(demo || folder.is_dir()) {
                return Err((k, "Choose a folder on this computer that exists.".into()));
            }
            let mut pairs = vec![Pair { old: f.old.clone(), new: f.new_folder.clone() }];
            pairs.extend(f.home.clone().filter(|h| !h.new.is_empty()));
            for &i in &f.sessions {
                let mut session = self.sessions[i].clone();
                session.cwd = folder.clone();
                out.push(Queued { session, pairs: pairs.clone() });
            }
        }
        Ok(out)
    }

    pub(crate) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        match self.phase {
            Phase::Pick => self.draw_pick(d, p, w, h),
            Phase::Paths(i) => self.draw_paths(d, p, w, h, i),
        }
    }

    fn draw_field(&mut self, d: &mut Draw<'_>, p: &mut Painter, r: Rect, at: usize, placeholder: &str) {
        let pal = d.pal;
        let typing = self.focus as usize == at;
        p.frame(r, 5.0, pal.field, if typing { pal.accent } else { pal.line });
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        self.fields[at].draw(p, r.inset(8.0), Face::Ui, 13.0, &colors, placeholder, typing, true);
        self.hits[at] = crate::fieldmouse::hit(p, r.inset(8.0), 13.0);
        d.hits.push((r, Target::Dialog(if at == 0 { FIELD_A } else { FIELD_B })));
    }

    fn draw_pick(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let pal = d.pal;
        let fixed = 202.0 + DIALOG_FOOTER;
        let rows = (((h - 48.0 - fixed) / ROW_H).floor() as usize).clamp(3, 9);
        self.rows_in_view = rows;
        let card = dialog_card(640.0, fixed + rows as f32 * ROW_H, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Import sessions");
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;
        let fr = Rect::new(x, card.y + 72.0, width - BROWSE_W - 8.0, 32.0);
        p.text(
            Face::Ui,
            12.0,
            x,
            fr.y - 9.0,
            "Claude folder (a copied .claude folder or its projects folder)",
            pal.muted,
            width,
        );
        self.draw_field(d, p, fr, 0, "Folder path");
        d.button(p, Rect::new(fr.right() + 8.0, fr.y, BROWSE_W, 32.0), "Browse…", false, BROWSE_A);
        let sr = Rect::new(x, fr.bottom() + 10.0, width, 32.0);
        self.draw_field(d, p, sr, 1, "Search sessions");
        let mut y = sr.bottom() + 18.0;
        if let Some((text, error)) = &self.message {
            let shown = if *error || self.sessions.is_empty() {
                text.clone()
            } else {
                format!("{} shown · {} ticked · {text} in the folder", self.shown.len(), self.picked.len())
            };
            p.text(Face::Ui, 12.0, x, y, &shown, if *error { pal.danger } else { pal.muted }, width);
        }
        y += 12.0;
        let list = Rect::new(x, y, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let now = crate::list::now_ms();
        let max_scroll = self.shown.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        for (k, &i) in self.shown.iter().enumerate().skip(self.scroll).take(rows) {
            let s = &self.sessions[i];
            let r = Rect::new(list.x, list.y + (k - self.scroll) as f32 * ROW_H, list.w, ROW_H);
            let hot = d.hover == Some(Target::Dialog(ROW + k as u32));
            if hot || (self.focus == LIST && self.highlight == Some(k)) {
                p.rbox(r.inset(2.0), 4.0, pal.selection);
            }
            let tick = Tick::new(self.picked.contains(&i));
            let tick = if self.focus == LIST && self.highlight == Some(k) { tick.with_focus() } else { tick };
            draw_tick(p, &pal, Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
            let tx = r.x + 20.0 + TICK;
            let tw = r.w - TICK - 32.0;
            p.text(Face::Semibold, 13.0, tx, r.y + 17.0, &s.title, pal.text, tw);
            let line = format!(
                "{}  ·  {}  ·  {}",
                folder_name(&s.cwd),
                crate::list::ago(now, s.last_active_ms),
                s.cwd.display()
            );
            p.text(Face::Ui, 12.0, tx, r.y + 35.0, &line, pal.muted, tw);
            d.hits.push((r, Target::Dialog(ROW + k as u32)));
        }
        if self.shown.is_empty() && self.root.is_some() {
            p.text(Face::Ui, 13.0, list.x + 12.0, list.y + 24.0, "No session matches.", pal.muted, list.w - 24.0);
        }
        p.restore(clip);
        let note = "Ticked sessions are handed over into a folder here. The copied folder is only read.";
        p.text(Face::Ui, 12.0, x, list.bottom() + 18.0, note, pal.muted, width);
        let disabled: &[u32] = if self.picked.is_empty() { &[OK] } else { &[] };
        d.footer_disabled(p, footer, &[("Next", true, OK), ("Cancel", false, CANCEL)], disabled);
    }

    fn draw_paths(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32, i: usize) {
        let pal = d.pal;
        let has_home = self.folders[i].home.is_some();
        let card = dialog_card(640.0, if has_home { 296.0 } else { 230.0 } + DIALOG_FOOTER, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Import sessions: where they go");
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;
        let n = self.folders.len();
        let f = &self.folders[i];
        let head = format!("Folder {} of {n}  ·  {} session(s)", i + 1, f.sessions.len());
        p.text(Face::Semibold, 13.0, x, card.y + 62.0, &head, pal.text, width);
        p.text(Face::Ui, 12.0, x, card.y + 88.0, &format!("Was  {}", f.old), pal.muted, width);
        let home_old = f.home.as_ref().map(|h| h.old.clone());
        let fr = Rect::new(x, card.y + 122.0, width - BROWSE_W - 8.0, 32.0);
        p.text(Face::Ui, 12.0, x, fr.y - 9.0, "Now", pal.muted, width);
        self.draw_field(d, p, fr, 0, "The folder on this computer");
        d.button(p, Rect::new(fr.right() + 8.0, fr.y, BROWSE_W, 32.0), "Browse…", false, BROWSE_A);
        let mut y = fr.bottom() + 24.0;
        if let Some(old) = home_old {
            p.text(Face::Ui, 12.0, x, y, &format!("Home was  {old}"), pal.muted, width);
            let hr = Rect::new(x, y + 12.0, width - BROWSE_W - 8.0, 32.0);
            self.draw_field(d, p, hr, 1, "Home on this computer");
            d.button(p, Rect::new(hr.right() + 8.0, hr.y, BROWSE_W, 32.0), "Browse…", false, BROWSE_B);
            y = hr.bottom() + 24.0;
        }
        let note = "The summary is told these moves and asked to write every path in its new form; Switch fixes any old path it leaves.";
        p.paragraph(Face::Ui, 12.0, x, y - 8.0, width, note, pal.muted);
        if let Some((text, error)) = &self.message {
            p.text(Face::Ui, 12.0, x, footer.y - 10.0, text, if *error { pal.danger } else { pal.muted }, width);
        }
        let last = i + 1 == n;
        let ok = if last { "Hand over" } else { "Next" };
        d.footer(p, footer, &[(ok, true, OK), ("Back", false, BACK), ("Cancel", false, CANCEL)]);
    }

    /// A click on `id`. False when the dialog closes.
    pub(crate) fn click(&mut self, st: &mut AppState, id: u32) -> bool {
        match (self.phase, id) {
            (_, CANCEL) => return false,
            (_, FIELD_A) => self.focus = 0,
            (_, FIELD_B) => self.focus = 1,
            (_, BROWSE_A | BROWSE_B) => {
                self.browsing = if id == BROWSE_A { 0 } else { 1 };
                self.focus = self.browsing;
                let start = PathBuf::from(self.fields[self.browsing as usize].text().trim());
                st.pick_folder_for_dialog(&start);
            }
            (Phase::Pick, OK) if !self.picked.is_empty() => self.ask_paths(st),
            (Phase::Pick, id) if id >= ROW => {
                self.focus = LIST;
                self.toggle((id - ROW) as usize);
            }
            (Phase::Paths(i), BACK) => {
                self.store();
                if i == 0 { self.back_to_pick() } else { self.show_folder(i - 1) }
            }
            (Phase::Paths(i), OK) => {
                self.store();
                let new = PathBuf::from(&self.folders[i].new_folder);
                if let Err(why) = make_folder(&new, st.source.is_demo()) {
                    self.message = Some((why, true));
                } else if i + 1 < self.folders.len() {
                    self.show_folder(i + 1);
                } else {
                    match self.queue(st.source.is_demo()) {
                        Ok(queued) => {
                            st.compact.imports.extend(queued);
                            if st.config.import_folder != self.root_text.trim() {
                                st.config.import_folder = self.root_text.trim().to_owned();
                                st.save_config();
                            }
                            return false;
                        }
                        Err((k, why)) => {
                            self.show_folder(k);
                            self.message = Some((why, true));
                        }
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// True when the key was used up; Enter and Escape otherwise go to the common routes.
    pub(crate) fn key(&mut self, st: &AppState, key: &KeyName, mods: Mods, text: Option<&str>) -> bool {
        let picking = self.phase == Phase::Pick;
        match key {
            KeyName::Escape => return false,
            KeyName::Tab => {
                let stops = if picking {
                    3
                } else if self.has_home() {
                    2
                } else {
                    1
                };
                let back = if mods.shift { stops - 1 } else { 1 };
                self.focus = (self.focus + back as u8) % stops as u8;
                if picking && self.focus == LIST && self.highlight.is_none() && !self.shown.is_empty() {
                    self.highlight = Some(self.scroll);
                }
            }
            KeyName::Enter if picking && self.focus == 0 => {
                self.read(st);
                self.focus = 1;
            }
            KeyName::Enter if picking && self.focus == 1 => self.focus = LIST,
            KeyName::Enter => return false,
            KeyName::Space if picking && self.focus == LIST => {
                if let Some(at) = self.highlight {
                    self.toggle(at);
                }
            }
            KeyName::Up | KeyName::Down if picking && (self.focus == LIST || self.focus == 1) => {
                let n = self.shown.len();
                if n == 0 {
                    return true;
                }
                self.focus = LIST;
                let at = match (self.highlight, key) {
                    (None, _) => self.scroll,
                    (Some(a), KeyName::Up) => a.saturating_sub(1),
                    (Some(a), _) => (a + 1).min(n - 1),
                };
                self.highlight = Some(at);
                self.reveal(at);
            }
            _ if self.focus < LIST => match self.fields[self.focus as usize].handle_key(key, mods, text, true) {
                Some(true) => self.edited(st),
                Some(false) => {}
                None => return false,
            },
            _ => return false,
        }
        true
    }

    fn has_home(&self) -> bool {
        matches!(self.phase, Phase::Paths(i) if self.folders[i].home.is_some())
    }

    fn reveal(&mut self, at: usize) {
        if at < self.scroll {
            self.scroll = at;
        } else if at >= self.scroll + self.rows_in_view {
            self.scroll = at + 1 - self.rows_in_view;
        }
    }

    /// A field's text changed (typed, or through its menu).
    pub(crate) fn edited(&mut self, st: &AppState) {
        match (self.phase, self.focus) {
            (Phase::Pick, 0) => self.read(st),
            (Phase::Pick, 1) => self.filter(),
            _ => self.message = None,
        }
    }

    pub(crate) fn text_input(&mut self, st: &AppState, text: &str) {
        if self.focus < LIST && self.fields[self.focus as usize].insert(text) {
            self.edited(st);
        }
    }

    pub(crate) fn wheel(&mut self, dy: f32) {
        let max = self.shown.len().saturating_sub(self.rows_in_view);
        let step = if dy > 0.0 { -3 } else { 3 };
        self.scroll = self.scroll.saturating_add_signed(step).min(max);
    }

    /// Field `b` (false: the first), for the shared mouse handling.
    pub(crate) fn field_parts(&mut self, b: bool) -> (&mut TextField, Option<FieldHit>) {
        let at = usize::from(b);
        (&mut self.fields[at], self.hits[at])
    }

    pub(crate) fn has_field(&self, b: bool) -> bool {
        !b || self.phase == Phase::Pick || self.has_home()
    }

    pub(crate) fn focus_field(&mut self, b: bool) {
        self.focus = u8::from(b);
    }

    pub(crate) fn focused_field(&self) -> Option<bool> {
        (self.focus < LIST).then_some(self.focus == 1)
    }
}

impl AppState {
    /// The system's folder picker for a dialog; the choice comes back as
    /// [`crate::state::Msg::FolderPicked`].
    fn pick_folder_for_dialog(&self, start: &Path) {
        if self.source.is_demo() {
            return;
        }
        let proxy = self.proxy.clone();
        let start = start.is_dir().then_some(start);
        mdshared_ui::platform::pick_folder_async(start, move |folder| {
            if let Some(folder) = folder
                && let Some(proxy) = proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(crate::state::Msg::FolderPicked(folder));
            }
        });
    }
}

#[cfg(test)]
#[path = "import_dialog/tests.rs"]
mod tests;
