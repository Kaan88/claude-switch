//! Read-only history for the two session pickers. Never part of the transcript scan.
use super::{
    model::{BUCKETS, Calendar, Filter},
    search::{Fields, Query},
};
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
use std::{collections::HashMap, path::PathBuf, time::Duration};

const BUDGET: Duration = Duration::from_secs(5);
pub const LABEL: &str = "Show OpenCode sessions";
type Row = (SessionSummary, PathBuf);
struct Verified {
    target: SessionTarget,
    folder: PathBuf,
    chat: bool,
    selection: u64,
}
#[derive(Default)]
pub struct History {
    pub rows: Vec<Row>,
    pub selected: Option<String>,
    pub palette: HashMap<u32, String>,
    pub failed: bool,
    pub snapshot: Option<(Vec<Entry>, Vec<u64>)>,
    pub loading: Option<Job<Result<Vec<Row>, &'static str>>>,
    opening: Option<Job<Result<Verified, &'static str>>>,
}

impl History {
    // Keep the palette's original entries and IDs even if a Claude scan
    // completes between typing a query and the OpenCode worker returning.
    pub fn merge_palette(&mut self, mut base: Vec<Entry>, times: Vec<u64>) -> Vec<Entry> {
        let previous: HashMap<_, _> = self.palette.drain().map(|(key, id)| (id, key)).collect();
        if self.rows.is_empty() {
            return base;
        }
        let mut next = previous.values().min().copied().unwrap_or(u32::MAX);
        let mut other = self
            .rows
            .iter()
            .map(|(s, folder)| {
                let key = previous.get(&s.id).copied().unwrap_or_else(|| {
                    next -= 1;
                    next
                });
                self.palette.insert(key, s.id.clone());
                (
                    s.updated,
                    Entry::new(key, format!("Open {}", s.title))
                        .hint(format!("OpenCode · {}", folder_name(folder)))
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
            self.oc_history = History::default();
            if had_rows {
                self.rebuild_view();
            }
        }
    }
    pub fn load_opencode_history(&mut self) {
        if cfg!(test)
            || self.source.is_demo()
            || !self.config.show_opencode_sessions
            || self.oc_history.loading.is_some()
        {
            return;
        }
        self.oc_history.loading = Job::start(self.wake_fn(), |_, _| link::list_all(Default::default(), BUDGET)).ok();
        self.oc_history.failed = self.oc_history.loading.is_none();
    }
    pub fn collect_opencode_history(&mut self) -> bool {
        let mut changed = false;
        if let Some(job) = self.oc_history.loading.take_if(|j| !j.running()) {
            let result = job.take().and_then(Result::ok);
            self.oc_history.failed = result.is_none();
            let rows = result.unwrap_or_default();
            if rows != self.oc_history.rows {
                self.oc_history.rows = rows;
                self.rebuild_view();
                if self.selected.is_none()
                    && self.oc_history.selected.is_none()
                    && !self.conversation_search.on
                    && self.scanned
                {
                    self.select_first();
                }
            }
            if let Some((base, times)) = self.oc_history.snapshot.take()
                && let Some(p) = &mut self.palette
            {
                p.set_entries(self.oc_history.merge_palette(base, times));
            }
            changed = true;
        }
        if let Some(job) = self.oc_history.opening.take_if(|j| !j.running()) {
            match job.take().and_then(Result::ok) {
                Some(open) if open.selection == self.tabs.selection_gen() => {
                    self.open_verified_history(open.target, open.folder, open.chat)
                }
                Some(_) => {}
                None => {
                    self.toast("Could not verify this OpenCode session.".into(), std::time::Instant::now());
                    self.load_opencode_history();
                }
            }
            changed = true;
        }
        changed
    }

    pub fn open_history(&mut self, id: &str) {
        self.oc_history.opening = None;
        let Some((s, folder)) = self.oc_history.rows.iter().find(|(s, _)| s.id == id) else { return };
        let target = SessionTarget { id: s.id.clone(), project: s.project.clone() };
        let folder = folder.clone();
        let chat = self.config.opencode_chat;
        // A native tab has an exact identity. Refocus it immediately, but
        // let the verified picker path handle a session that moved.
        if let Some((tab, attached)) = self.history_chat(id) {
            if attached.session.is_some()
                && attached.project == target.project
                && crate::opencode_chat::session::listing::same_folder(&attached.folder, &folder)
            {
                self.show_tab(tab);
                return;
            }
        } else if let Some(tab) = self.history_terminal(id, &folder) {
            self.show_tab(tab);
            return;
        } else if !chat && !self.opencode_terminal_warned {
            self.dialog = Some(Dialog::Confirm {
                title: "Open in terminal?".into(),
                text: crate::opencode_chat_tab::TERMINAL_WARNING.into(),
                ok: "Open".into(),
                then: Pending::OpenHistory { target, folder },
            });
            return;
        }
        self.verify_history(target, folder, chat);
    }
    fn history_terminal(&self, id: &str, folder: &std::path::Path) -> Option<u64> {
        self.tabs
            .list
            .iter()
            .find(|t| {
                t.opencode_companion.as_deref() == Some(id)
                    && t.opencode
                        .as_deref()
                        .is_some_and(|dir| crate::opencode_chat::session::listing::same_folder(dir, folder))
                    && (self.source.is_demo() || t.any_running())
            })
            .map(|t| t.id)
    }
    fn history_chat(&self, id: &str) -> Option<(u64, Attach)> {
        self.tabs.list.iter().find_map(|t| {
            let a = t.opencode_chat.as_ref()?.attach();
            (a.session.as_ref().or(a.planned_session.as_ref()).is_some_and(|s| s == id)).then_some((t.id, a))
        })
    }
    pub fn verify_history(&mut self, target: SessionTarget, folder: PathBuf, chat: bool) {
        if !self.config.show_opencode_sessions {
            return;
        }
        if self.source.is_demo() {
            self.open_verified_history(target, folder, chat);
            return;
        }
        if cfg!(test) {
            return;
        }
        let selection = self.tabs.selection_gen();
        self.oc_history.opening = Job::start(self.wake_fn(), move |_, _| {
            let target = link::verify_listed(Default::default(), folder.clone(), target, BUDGET)?;
            Ok(Verified { target, folder, chat, selection })
        })
        .ok();
        if self.oc_history.opening.is_none() {
            self.toast("Could not start OpenCode session lookup.".into(), std::time::Instant::now());
        }
    }
    fn open_verified_history(&mut self, target: SessionTarget, folder: PathBuf, chat: bool) {
        let existing_chat = self.history_chat(&target.id).is_some();
        if !existing_chat && let Some(tab) = self.history_terminal(&target.id, &folder) {
            self.show_tab(tab);
            return;
        }
        let result = if chat || existing_chat {
            self.open_native_chat(
                Attach { folder, session: Some(target.id), project: target.project, ..Default::default() },
                None,
                true,
            )
        } else if self.opencode_terminal_warned {
            self.open_opencode_tab(&folder, crate::opencode_tab::Start::Session(target.id))
        } else {
            return;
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
    pub fn history_cursor(&self) -> Option<usize> {
        let id = self.oc_history.selected.as_ref()?;
        let i = self.oc_history.rows.iter().position(|(s, _)| s.id == *id)?;
        let &(group, row) = self.row_locations.get(&(self.sessions.len() + i))?;
        self.sections.index(mdshared_ui::sections::Entry::Row { group, row })
    }
    pub fn select_history(&mut self, entry: usize) -> bool {
        let Some((s, _)) = self.history_at(entry) else { return false };
        self.oc_history.selected = Some(s.id.clone());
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
            if score.is_none() {
                continue;
            }
            let (key, name) = match self.list_mode() {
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
                    while rows.peek().is_some_and(|&j| ranks[j] > ranks[i]) {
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
mod tests {
    use super::*;
    use crate::{actions, dialogs, source::Source, view::chat::readme_shots};
    use std::time::Instant;
    fn seed(st: &mut AppState) {
        let now = super::super::now_ms();
        st.oc_history.rows =
            [("ses_a", "Review the map tile cache", "atlas"), ("ses_b", "Update the release notes", "handbook")]
                .into_iter()
                .enumerate()
                .map(|(i, (id, title, folder))| {
                    (
                        SessionSummary {
                            id: id.into(),
                            title: title.into(),
                            project: Some("project".into()),
                            updated: now.saturating_sub(i as u64 * 240000),
                        },
                        PathBuf::from(folder),
                    )
                })
                .collect();
        st.rebuild_view();
    }
    fn demo() -> AppState {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        st
    }
    fn claude(st: &AppState) -> Vec<String> {
        (0..st.sections.len()).filter_map(|e| st.session_at(e)).map(|i| st.sessions[i].id.clone()).collect()
    }
    #[test]
    fn switch_keeps_claude_order_index_selection_and_scan() {
        for mode in Mode::ALL {
            let mut st = demo();
            st.config.sessions_mode = mode;
            st.rebuild_view();
            let before = claude(&st);
            let index = st.by_id.clone();
            let selected = st.selected.clone();
            assert!(st.config.show_opencode_sessions);
            seed(&mut st);
            assert_eq!(claude(&st), before);
            assert_eq!(st.by_id, index);
            assert_eq!(st.selected, selected);
            assert_eq!((0..st.sections.len()).filter(|&e| st.history_at(e).is_some()).count(), 2);
            st.set_opencode_sessions(false);
            assert_eq!(claude(&st), before);
            assert_eq!(st.selected, selected);
            st.open_palette();
            assert!(st.oc_history.palette.is_empty());
            st.set_opencode_sessions(true);
            assert_eq!(claude(&st), before);
            assert!(st.scan_job.is_none() && st.last_scan.is_none());
        }
    }
    #[test]
    fn search_enter_palette_and_existing_tab() {
        let mut st = demo();
        seed(&mut st);
        st.config.opencode_chat = true;
        st.search.set_text("title:tile in:atlas");
        st.after_search();
        assert_eq!(st.oc_history.selected.as_deref(), Some("ses_a"));
        assert!(st.selected.is_none() && st.selected_session().is_none());
        st.command(Instant::now(), actions::OPEN_LAST, None);
        let id = st.tabs.active.unwrap();
        assert_eq!(st.tabs.get(id).unwrap().opencode_chat_session().as_deref(), Some("ses_a"));
        st.show_sessions();
        st.config.opencode_chat = false;
        st.open_palette();
        let p = st.palette.as_mut().unwrap();
        p.set_query("Review the map tile cache");
        let choice = p.selected_id().unwrap();
        assert_eq!(st.oc_history.palette[&choice], "ses_a");
        st.palette = None;
        st.command(Instant::now(), choice, None);
        assert_eq!(st.tabs.active, Some(id));
        assert_eq!(st.tabs.list.len(), 1);
    }
    #[test]
    fn late_history_preserves_the_palette_query_and_claude_selection() {
        let mut st = demo();
        seed(&mut st);
        let rows = std::mem::take(&mut st.oc_history.rows);
        st.rebuild_view();
        st.oc_history.loading = Some(Job::start(st.wake_fn(), move |_, _| Ok(rows)).unwrap());
        st.open_palette();
        let p = st.palette.as_mut().unwrap();
        p.set_query("quiet the crlf");
        let selected = p.selected_id().unwrap();
        let before = st.palette_sessions.clone();
        assert!(before.contains_key(&selected));
        while st.oc_history.loading.as_ref().unwrap().running() {
            std::thread::yield_now();
        }
        assert!(st.collect_opencode_history());
        let p = st.palette.as_ref().unwrap();
        assert_eq!(p.query(), "quiet the crlf");
        assert_eq!(p.selected_id(), Some(selected));
        assert_eq!(st.palette_sessions, before);
        assert_eq!(st.oc_history.palette.len(), 2);
    }

    #[test]
    fn terminal_confirms_once_then_reuses_session() {
        let mut st = demo();
        seed(&mut st);
        st.open_history("ses_b");
        assert!(matches!(st.dialog, Some(Dialog::Confirm { then: Pending::OpenHistory { .. }, .. })));
        assert!(st.tabs.list.is_empty());
        dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.);
        let tab = st.tabs.active.unwrap();
        assert_eq!(st.tabs.get(tab).unwrap().opencode_companion.as_deref(), Some("ses_b"));
        st.open_history("ses_a");
        assert_eq!(st.tabs.list.len(), 2);
        st.open_history("ses_b");
        assert_eq!(st.tabs.active, Some(tab));
        assert_eq!(st.tabs.list.len(), 2);
    }
    #[test]
    fn history_badge_and_switch_offscreen() {
        let mut st = readme_shots::window(true);
        seed(&mut st);
        let size = readme_shots::Size { w: 1260., h: 800., scale: 1. };
        let frame = readme_shots::settled_at(&mut st, Instant::now() + Duration::from_secs(1), size);
        assert!(st.rect_of(crate::state::Target::OpenCodeSessions).is_some());
        let entry = st.sections.visible().into_iter().find(|&e| st.history_at(e).is_some()).unwrap();
        let row = st.rect_of(crate::state::Target::Entry(entry)).unwrap();
        // At 1x, check the badge interior for both the tinted fill and light lettering.
        let mut fill = 0;
        let mut ink = 0;
        for y in 3..17 {
            for x in 21..82 {
                let i = (((row.cy() as u32 + y) * frame.width + row.x as u32 + x) * 4) as usize;
                let rgb = &frame.pixels[i..i + 3];
                fill += usize::from(rgb[0].abs_diff(rgb[2]) > 12);
                ink += usize::from(rgb.iter().all(|&v| v > 150));
            }
        }
        assert!(fill > 100 && ink > 20, "badge fill {fill}, ink {ink}");
        if let Some(dir) = std::env::var_os("CLAUDE_SWITCH_OPENCODE_SETTINGS_SHOT") {
            std::fs::create_dir_all(&dir).unwrap();
            frame.write_png(&PathBuf::from(dir).join("sessions-opencode.png")).unwrap();
        }
    }
}
