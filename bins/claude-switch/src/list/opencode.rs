//! Read-only history for the two session pickers. Never part of the transcript scan. The rows are
//! OpenCode's sessions and the native agent's (`super::native`), newest first; a native row opens
//! its native tab.
use super::{
    model::{BUCKETS, Calendar, Filter},
    search::{Fields, Query},
};
use crate::text_hint::TextHint;
use crate::{
    dialogs::{Dialog, Pending},
    opencode_chat::{
        link,
        types::{Attach, SessionSummary, SessionTarget},
    },
    state::{AppState, ViewGroup},
};
use claude_switch_core::{
    grouping::Mode,
    sessions::{folder_key, folder_name},
};
use mdshared_app::job::Job;
use mdshared_ui::palette::Entry;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use winit::keyboard::PhysicalKey;

const BUDGET: Duration = Duration::from_secs(5);
pub const LABEL: &str = "Show OpenCode sessions";
type Row = (SessionSummary, PathBuf);
/// Captured when the row is presented. A later listing cannot redirect a choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    target: SessionTarget,
    folder: PathBuf,
    /// A native agent session, with the model it last ran on.
    native: Option<Option<String>>,
}
impl Choice {
    pub(super) fn new((s, folder): &Row) -> Self {
        Self {
            target: SessionTarget { id: s.id.clone(), project: s.project.clone() },
            folder: folder.clone(),
            native: None,
        }
    }
}

/// Job publishes its result before waking us and clears running only after
/// the wake. Take the result directly. A missing wake or a worker panic
/// must not leave a request outstanding indefinitely.
pub struct Lookup<T> {
    job: Job<Result<T, &'static str>>,
    deadline: Instant,
}
impl<T: Send + 'static> Lookup<T> {
    fn new(job: Job<Result<T, &'static str>>, started: Instant) -> Self {
        Self { job, deadline: started + BUDGET }
    }
    fn take(&self, now: Instant) -> Option<Result<T, &'static str>> {
        if now >= self.deadline { Some(Err("OpenCode lookup timed out")) } else { self.job.take() }
    }
}

struct Opening {
    selection: u64,
    chat: bool,
    lookup: Lookup<Choice>,
}
#[derive(Default)]
pub struct History {
    pub rows: Vec<Row>,
    pub selected: Option<String>,
    pub palette: HashMap<u32, Choice>,
    pub failed: bool,
    pub snapshot: Option<(Vec<Entry>, Vec<u64>)>,
    pub loading: Option<Lookup<Vec<Row>>>,
    /// OpenCode's own rows as last listed; `rows` is these and the native ones.
    opencode_rows: Vec<Row>,
    /// The native sessions as last indexed, and the running index.
    native_rows: Vec<super::native::NativeRow>,
    native_loading: Option<Job<Vec<super::native::NativeRow>>>,
    opening: Option<Opening>,
    physical: Option<PhysicalKey>,
    suppressed: HashSet<PhysicalKey>,
    #[cfg(test)]
    registration: Option<PathBuf>,
}

impl History {
    pub(crate) fn native_row(&self, id: &str) -> Option<&super::native::NativeRow> {
        self.native_rows.iter().find(|n| n.summary.id == id)
    }
    /// Whether the row with this id is a native agent session.
    pub fn is_native(&self, id: &str) -> bool {
        self.native_rows.iter().any(|n| n.summary.id == id)
    }

    /// What pressing `row` opens.
    pub fn choice(&self, row: &Row) -> Choice {
        let native = self.native_rows.iter().find(|n| n.summary.id == row.0.id).map(|n| n.model.clone());
        Choice { native, ..Choice::new(row) }
    }

    /// The rows from both lists, newest first.
    fn combined(&self, marks: &claude_switch_core::marks::Marks) -> Vec<Row> {
        let mut rows = self.opencode_rows.clone();
        rows.extend(self.native_rows.iter().map(|n| {
            let mut summary = n.summary.clone();
            if let Some(name) = marks.name(&summary.id) {
                summary.title = name.into();
            }
            let folder = marks.folder(&summary.id).map(PathBuf::from).unwrap_or_else(|| n.folder.clone());
            (summary, folder)
        }));
        rows.sort_by_key(|b| std::cmp::Reverse(b.0.updated));
        rows
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.loading
            .as_ref()
            .map(|l| l.deadline)
            .into_iter()
            .chain(self.opening.as_ref().map(|o| o.lookup.deadline))
            .min()
    }

    // The raw key precedes the host's reduced press. A fresh down also
    // ends a previous press whose release was lost while unfocused.
    pub fn physical_key(&mut self, key: PhysicalKey, pressed: bool, repeat: bool) {
        self.physical = pressed.then_some(key);
        if !pressed || !repeat {
            self.suppressed.remove(&key);
        }
    }

    pub fn end_event(&mut self) {
        self.physical = None;
    }

    // A press consumed by activation or verification can outlast the job.
    // Each key stays suppressed until its own release or fresh press.
    fn suppress_repeats(&mut self) {
        if let Some(key) = self.physical {
            self.suppressed.insert(key);
        }
    }

    pub fn pending(&self) -> bool {
        self.opening.is_some()
    }

    // Gate input before dispatch, including repeats, paste shortcuts, mouse
    // reports and IME commits. Never replay it into either session.
    pub fn hold_input(&mut self, event: &mdshared_ui::host::Event) -> bool {
        use mdshared_ui::{host::Event, keys::KeyName};
        if matches!(event, Event::Key(k) if k.repeat) && self.physical.is_some_and(|key| self.suppressed.contains(&key))
        {
            return true;
        }
        if !self.pending() {
            return false;
        }
        match event {
            Event::Key(key) => {
                self.suppress_repeats();
                if key.name == Some(KeyName::Escape) {
                    self.opening = None;
                }
                true
            }
            Event::Text(_)
            | Event::FilesDropped(_)
            | Event::MenuKey { .. }
            | Event::Press { .. }
            | Event::Release { .. }
            | Event::Wheel { .. }
            | Event::PointerMove { .. } => true,
            _ => false,
        }
    }

    // The toolkit remembers a press by row number. Freeze this palette's
    // entries after a press, even if the release or focus is lost.
    pub fn palette_pressed(&mut self) {
        self.snapshot = None;
    }

    pub fn merge_palette(&mut self, mut base: Vec<Entry>, times: Vec<u64>) -> Vec<Entry> {
        self.palette.clear();
        if self.rows.is_empty() {
            return base;
        }
        let choices: Vec<Choice> = self.rows.iter().map(|row| self.choice(row)).collect();
        let mut other = self
            .rows
            .iter()
            .zip(choices)
            .enumerate()
            .map(|(i, (row, choice))| {
                let (s, folder) = row;
                let key = u32::MAX - 1 - i as u32;
                let kind = if choice.native.is_some() { "Native" } else { "OpenCode" };
                self.palette.insert(key, choice);
                (
                    s.updated,
                    Entry::new(key, format!("Open {}", s.title))
                        .text_hint(format!("{kind} · {}", folder_name(folder)))
                        .group(2),
                )
            })
            .peekable();
        let sessions = base.split_off(base.len() - times.len());
        for (entry, time) in sessions.into_iter().zip(times) {
            while other.peek().is_some_and(|(updated, _)| *updated > time) {
                base.push(other.next().unwrap().1);
            }
            base.push(entry);
        }
        base.extend(other.map(|(_, entry)| entry));
        base
    }
}

impl AppState {
    pub fn set_opencode_sessions(&mut self, on: bool) {
        self.config.show_opencode_sessions = on;
        if on {
            self.load_opencode_history();
        } else {
            let had_rows = !self.oc_history.rows.is_empty();
            self.oc_history =
                History { suppressed: std::mem::take(&mut self.oc_history.suppressed), ..Default::default() };
            if had_rows {
                self.rebuild_view();
            }
        }
    }
    pub fn load_opencode_history(&mut self) {
        self.load_native_history();
        if cfg!(test)
            || self.source.is_demo()
            || !self.config.show_opencode_sessions
            || self.oc_history.loading.is_some()
        {
            return;
        }
        let started = Instant::now();
        self.oc_history.loading = Job::start(self.wake_fn(), |_, _| link::list_all(Default::default(), BUDGET))
            .ok()
            .map(|job| Lookup::new(job, started));
        self.oc_history.failed = self.oc_history.loading.is_none();
    }
    /// Indexes the native sessions off the window thread.
    pub fn load_native_history(&mut self) {
        let crate::source::Source::Real(roots) = &self.source else { return };
        if !self.config.show_opencode_sessions || self.oc_history.native_loading.is_some() {
            return;
        }
        let roots = roots.clone();
        self.oc_history.native_loading = Job::start(self.wake_fn(), move |_, _| super::native::index(&roots)).ok();
    }

    pub fn collect_opencode_history(&mut self) -> bool {
        self.collect_history_at(Instant::now())
    }
    fn collect_history_at(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(rows) = self.oc_history.native_loading.as_ref().and_then(|j| j.take()) {
            self.oc_history.native_loading = None;
            if rows != self.oc_history.native_rows {
                self.oc_history.native_rows = rows;
                let combined = self.oc_history.combined(&self.marks);
                self.replace_history(combined);
                changed = true;
            }
        }
        if let Some(result) = self.oc_history.loading.as_ref().and_then(|l| l.take(now)) {
            self.oc_history.loading = None;
            let result = result.ok();
            self.oc_history.failed = result.is_none();
            self.oc_history.opencode_rows = result.unwrap_or_default();
            let rows = self.oc_history.combined(&self.marks);
            if rows != self.oc_history.rows {
                self.replace_history(rows);
            }
            // Only an initially empty history can populate a palette in place.
            // Keep its old entries if the toolkit's result limit would evict
            // the selected command. No limit or ranking rules duplicated here.
            if let Some((base, times)) = self.oc_history.snapshot.take()
                && let Some(p) = &mut self.palette
                && !self.oc_history.rows.is_empty()
            {
                let entries = self.oc_history.merge_palette(base, times);
                if let Some(selected) = p.selected_id()
                    && !p.needle().is_empty()
                {
                    let mut preview = mdshared_ui::palette::Palette::new();
                    preview.set_entries(entries.clone());
                    preview.open(p.query());
                    if preview.listed_ids().contains(&selected) {
                        p.set_entries(entries);
                    } else {
                        self.oc_history.palette.clear();
                    }
                } else {
                    p.set_entries(entries);
                }
            }
            changed = true;
        }
        if let Some(result) = self.oc_history.opening.as_ref().and_then(|o| o.lookup.take(now)) {
            let open = self.oc_history.opening.take().unwrap();
            if open.selection == self.tabs.selection_gen() {
                if let Ok(choice) = result {
                    self.open_verified_history(choice, open.chat);
                } else {
                    self.toast(
                        "Could not verify the OpenCode session, folder or project. Refresh and choose again.".into(),
                        std::time::Instant::now(),
                    );
                    self.load_opencode_history();
                }
            }
            changed = true;
        }
        changed
    }

    pub(crate) fn refresh_native_rows(&mut self) {
        self.replace_history(self.oc_history.combined(&self.marks));
    }

    fn replace_history(&mut self, rows: Vec<Row>) {
        use crate::state::Target;
        let pin = if let Some(Target::Pin(e)) = self.pressed {
            self.session_at(e).map(|i| self.sessions[i].id.clone())
        } else {
            None
        };
        self.oc_history.rows = rows;
        // Never select or mark anything seen on a history wake.
        self.rebuild_view();
        if let Some(id) = pin {
            self.pressed = self.entry_of(&id).map(Target::Pin);
        }
    }

    pub fn open_history(&mut self, choice: Choice) {
        self.oc_history.suppress_repeats();
        if let Some(model) = choice.native.clone() {
            return self.open_native_history(choice, model);
        }
        let chat = self.config.opencode_chat;
        if !chat && !self.opencode_terminal_warned && !self.has_history_chat(&choice.target.id) {
            self.confirm_history(choice);
        } else {
            self.verify_history(choice, chat);
        }
    }

    fn confirm_history(&mut self, choice: Choice) {
        self.dialog = Some(Dialog::Confirm {
            title: "Open in terminal?".into(),
            text: crate::opencode_chat_tab::TERMINAL_WARNING.into(),
            ok: "Open".into(),
            then: Pending::OpenHistory(choice),
        });
    }

    fn has_history_chat(&self, id: &str) -> bool {
        self.tabs.list.iter().any(|tab| tab.owns_opencode_chat(id))
    }

    pub fn verify_history(&mut self, choice: Choice, chat: bool) {
        if !self.config.show_opencode_sessions {
            return;
        }
        self.oc_history.suppress_repeats();
        #[cfg(test)]
        let registration_path = self.oc_history.registration.clone();
        #[cfg(not(test))]
        let registration_path: Option<PathBuf> = None;
        if self.source.is_demo() && registration_path.is_none() {
            self.open_verified_history(choice, chat);
            return;
        }
        if cfg!(test) && registration_path.is_none() {
            return;
        }
        let selection = self.tabs.selection_gen();
        self.pointer_lost();
        let started = Instant::now();
        self.oc_history.opening = Job::start(self.wake_fn(), move |_, _| {
            let config = link::LinkConfig { registration_path, ..Default::default() };
            let target = link::verify_listed(config, choice.folder.clone(), choice.target, BUDGET)?;
            Ok(Choice { target, folder: choice.folder, native: None })
        })
        .ok()
        .map(|job| Opening { selection, chat, lookup: Lookup::new(job, started) });
        if self.oc_history.opening.is_none() {
            self.toast("Could not start OpenCode session lookup.".into(), std::time::Instant::now());
        }
    }

    fn open_verified_history(&mut self, choice: Choice, chat: bool) {
        let existing_chat = self.has_history_chat(&choice.target.id);
        // A TUI can switch sessions after launch. Verification proves the session
        // exists, not which terminal displays it. Only a chat can be reused.
        if !existing_chat && !chat && !self.opencode_terminal_warned {
            self.confirm_history(choice);
            return;
        }
        let Choice { target, folder, .. } = choice;
        let result = if chat || existing_chat {
            self.open_native_chat(
                Attach { folder, session: Some(target.id), project: target.project, ..Default::default() },
                None,
                true,
            )
        } else {
            self.open_opencode_tab(&folder, crate::opencode_tab::Start::Session(target.id))
        };
        if let Err(e) = result {
            self.toast(e, std::time::Instant::now());
        }
    }

    // ViewGroup indices after the last Claude row address this projection only.
    pub fn history_at(&self, entry: usize) -> Option<&Row> {
        let i = self.view_index(entry)?.checked_sub(self.sessions.len())?;
        self.oc_history.rows.get(i)
    }
    // List selection follows an id through refreshes. Capture exactly the
    // displayed location at activation, then keep it fixed for verification.
    pub(crate) fn selected_native_row(&self) -> Option<&Row> {
        self.history_at(self.history_cursor()?).filter(|(s, _)| self.oc_history.is_native(&s.id))
    }
    pub fn selected_history(&self) -> Option<Choice> {
        self.history_at(self.history_cursor()?).map(|r| self.oc_history.choice(r))
    }

    /// A native session from the list: its tab, reopened on the endpoint that has its model (else
    /// the first with a model), with its conversation from the file.
    fn open_native_history(&mut self, choice: Choice, model: Option<String>) {
        if let Err(why) = self.open_native_session(&choice.folder, choice.target.id, model) {
            self.error("The session was not opened", why);
        }
    }
    pub fn history_cursor(&self) -> Option<usize> {
        let id = self.oc_history.selected.as_ref()?;
        let i = self.oc_history.rows.iter().position(|(s, _)| s.id == *id)?;
        let &(group, row) = self.row_locations.get(&(self.sessions.len() + i))?;
        self.sections.index(mdshared_ui::sections::Entry::Row { group, row })
    }
    pub fn select_history(&mut self, entry: usize) -> bool {
        let Some(row) = self.history_at(entry) else { return false };
        self.oc_history.selected = Some(row.0.id.clone());
        self.selected = None;
        self.details_reader = None;
        self.session_size.cancel();
        self.cancel_related();
        true
    }
}

impl AppState {
    // Merge into completed Claude groups. In particular, a newer OpenCode session
    // must not promote a folder past another folder, or split up a Claude thread.
    pub(super) fn merge_history(
        &self,
        groups: &mut Vec<ViewGroup>,
        query: &Query,
        calendar: &Calendar,
        ranked: &[(i32, usize)],
    ) {
        if self.filter != Filter::All || !self.config.show_opencode_sessions || self.oc_history.rows.is_empty() {
            return;
        }
        let mut ranks = vec![(0, 0); self.sessions.len()];
        for &(score, i) in ranked {
            ranks[i] = (score, self.sessions[i].last_active_ms);
        }
        let mut additions = HashMap::<String, ViewGroup>::new();
        for (s, path) in &self.oc_history.rows {
            let index = ranks.len();
            let folder = folder_name(path);
            let score = if query.is_empty() {
                Some(0)
            } else {
                query.score(&Fields {
                    name: None,
                    title: &s.title,
                    prompt: "",
                    folder: &folder,
                    path: path.to_str().unwrap_or_default(),
                    branch: None,
                    topic: None,
                    project: None,
                })
            };
            ranks.push((score.unwrap_or_default(), s.updated));
            if score.is_none() || (!self.config.show_hidden && self.marks.hidden(&s.id)) {
                continue;
            }
            let (key, name) = if self.marks.pinned(&s.id) {
                ("pinned".into(), "Pinned".into())
            } else {
                match self.list_mode() {
                    Mode::Recent => {
                        let b = calendar.bucket(s.updated);
                        (format!("recent:{b}"), BUCKETS[b].into())
                    }
                    Mode::Projects if self.config.group_by_folder => (format!("folder:{}", folder_key(path)), folder),
                    Mode::Projects => {
                        let key = folder_key(path);
                        match self.grouping.projects.get(&key) {
                            Some(p) => (format!("project:{}", p.key), p.name.clone()),
                            None => (format!("project:{key}"), folder),
                        }
                    }
                    Mode::Threads => (format!("thread:opencode:{}", s.id), String::new()),
                    Mode::Topics if self.config.meaning.on() && self.config.meaning.group_topics => {
                        ("subject-none".into(), "Not summarized".into())
                    }
                    Mode::Topics => ("topic-none".into(), "No topic".into()),
                }
            };
            additions.entry(key.clone()).or_insert_with(|| ViewGroup { key, name, rows: vec![] }).rows.push(index);
        }
        for group in additions.values_mut() {
            group.rows.sort_by_key(|&i| std::cmp::Reverse(ranks[i]));
        }
        let recent = self.list_mode() == Mode::Recent;
        let mut extra = Vec::new();
        for g in groups.iter_mut() {
            if let Some(add) = additions.remove(&g.key) {
                let mut rows = add.rows.into_iter().peekable();
                let mut merged = Vec::with_capacity(g.rows.len() + rows.len());
                for i in g.rows.drain(..) {
                    // A sitting has one position, that of its first member.
                    while !matches!(self.grouping.brackets.get(&i), Some((false, _)))
                        && rows.peek().is_some_and(|&j| ranks[j] > ranks[i])
                    {
                        merged.push(rows.next().unwrap());
                    }
                    merged.push(i);
                }
                merged.extend(rows);
                g.rows = merged;
            }
        }
        extra.extend(additions.into_values());
        let order = |a: &ViewGroup, b: &ViewGroup| {
            if recent { a.key.cmp(&b.key) } else { ranks[b.rows[0]].cmp(&ranks[a.rows[0]]) }
        };
        extra.sort_by(|a, b| order(a, b).then_with(|| a.key.cmp(&b.key)));
        if let Some(index) = extra.iter().position(|g| g.key == "pinned") {
            groups.insert(0, extra.remove(index));
        }
        let mut extra = extra.into_iter().peekable();
        let mut merged = Vec::new();
        for g in groups.drain(..) {
            if !matches!(g.key.as_str(), "pinned" | "session-id")
                && !g.rows.iter().any(|&i| self.sessions.get(i).is_some_and(|s| self.marks.pinned(&s.id)))
            {
                while extra.peek().is_some_and(|new| order(new, &g).is_lt()) {
                    merged.push(extra.next().unwrap());
                }
            }
            merged.push(g);
        }
        merged.extend(extra);
        *groups = merged;
    }
}

#[cfg(test)]
mod tests;
