//! Debounced search worker and projection into the normal selectable session rows.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::fulltext::{Hits, Query};
use mdshared_app::job::Job;
use mdshared_ui::sections::Sections;

use claude_switch_core::sessions::folder_name;

use crate::list::model::SessionFields;
use crate::state::{AppState, Focus, ROW_H, ViewGroup};

const PAUSE: Duration = Duration::from_millis(220);
pub const SNIPPET_LINE_H: f32 = 17.0;
type Inbox = Arc<Mutex<HashMap<String, Hits>>>;

struct SearchJob {
    inbox: Inbox,
    job: Job<usize>,
}

#[derive(Default)]
pub struct Search {
    pub on: bool,
    pub due: Option<Instant>,
    worker: Option<SearchJob>,
    found: HashMap<String, Hits>,
    skipped: usize,
    failed: bool,
}

impl Search {
    pub fn hits(&self, id: &str) -> Option<&Hits> {
        if self.on { self.found.get(id) } else { None }
    }

    fn cancel(&mut self) {
        if let Some(running) = self.worker.take() {
            running.job.cancel();
        }
    }

    pub fn status(&self, query: &str, visible: usize) -> String {
        let (filters, words) = crate::list::search::conversation_split(query);
        if words.is_empty() {
            if filters.is_empty() {
                "Type to search prompts and replies".into()
            } else {
                "Add a word to look for in these sessions".into()
            }
        } else if self.due.is_some() || self.worker.is_some() {
            format!("Searching\u{2026}  {visible} found")
        } else if self.failed {
            "Could not start search".into()
        } else {
            let result = match visible {
                0 => "No matches".into(),
                1 => "1 session found".into(),
                _ => format!("{visible} sessions found"),
            };
            if self.skipped == 0 { result } else { format!("{result} · {} unreadable", self.skipped) }
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl AppState {
    /// The list's search found nothing: it offers to look inside the conversations instead
    /// (a button in the empty list, or Enter in the search box).
    pub fn offers_conversation_search(&self) -> bool {
        self.scanned
            && !self.conversation_search.on
            && self.groups.is_empty()
            && !crate::list::search::is_blank(self.search.text())
    }

    pub fn toggle_conversation_search(&mut self, now: Instant) {
        self.show_sessions();
        self.focus = Focus::Search;
        self.conversation_search.on = !self.conversation_search.on;
        if self.conversation_search.on {
            self.carry_scope_into_conversations();
        }
        self.restart_conversation_search(now);
        self.rebuild_view();
        self.sections.scroll = 0.0;
        if self.selected.as_deref().is_none_or(|id| self.entry_of(id).is_none()) {
            self.select_first();
        }
        self.reveal_selected();
    }

    pub fn restart_conversation_search(&mut self, now: Instant) {
        let search = &mut self.conversation_search;
        search.cancel();
        search.found.clear();
        search.skipped = 0;
        search.failed = false;
        search.due = (search.on && !crate::list::search::conversation_split(self.search.text()).1.is_empty())
            .then_some(now + PAUSE);
    }

    pub fn start_conversation_search(&mut self, now: Instant) -> bool {
        if !self.scanned || self.conversation_search.due.is_none_or(|at| at > now) {
            return false;
        }
        self.conversation_search.due = None;
        // `in:cornell caustica`: the filters pick the sessions, the other words are looked for.
        let (filters, words) = crate::list::search::conversation_parts(self.search.text());
        let Some(query) = Query::from_terms(&words) else { return false };
        let demo = self.source.is_demo();
        let mut files: Vec<_> = self
            .sessions
            .iter()
            .filter(|s| {
                let folder = folder_name(&s.cwd);
                filters.score(&SessionFields::new(s, self.marks.name(&s.id), &folder).search()).is_some()
            })
            .map(|s| (s.last_active_ms, s.id.clone(), s.file.clone(), demo.then(|| s.last_prompt.clone())))
            .collect();
        let inbox: Inbox = Default::default();
        let updates = inbox.clone();
        let wake = self.wake_fn();
        let job = Job::start(self.wake_fn(), move |cancel, _| {
            files.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let mut skipped = 0;
            for (_, id, file, prompt) in files {
                if cancel.cancelled() {
                    break;
                }
                let publish = |hits: &Hits| {
                    let notify = {
                        let mut batch = updates.lock().unwrap_or_else(|err| err.into_inner());
                        let empty = batch.is_empty();
                        batch.insert(id.clone(), hits.clone());
                        empty
                    };
                    if notify {
                        wake();
                    }
                };
                let result = if let Some(prompt) = prompt {
                    let fixture = crate::conversation_demo::transcript(&file, &prompt);
                    query.scan(fixture.as_bytes(), || cancel.cancelled(), publish)
                } else {
                    File::open(file).and_then(|file| {
                        let len = file.metadata()?.len();
                        query.scan(file.take(len), || cancel.cancelled(), publish)
                    })
                };
                skipped += usize::from(result.is_err());
            }
            skipped
        });
        match job {
            Ok(job) => self.conversation_search.worker = Some(SearchJob { inbox, job }),
            Err(_) => self.conversation_search.failed = true,
        }
        true
    }

    pub fn take_conversation_search(&mut self) -> bool {
        let search = &mut self.conversation_search;
        let Some(worker) = &search.worker else { return false };
        let done = worker.job.take().or_else(|| (!worker.job.running()).then_some(0));
        let incoming = std::mem::take(&mut *worker.inbox.lock().unwrap_or_else(|err| err.into_inner()));
        let changed = !incoming.is_empty();
        search.found.extend(incoming);
        if let Some(skipped) = done {
            search.skipped = skipped;
            search.worker = None;
        }
        if changed {
            self.rebuild_view();
            if self.selected.as_deref().is_none_or(|id| self.entry_of(id).is_none()) {
                self.select_first();
            }
        }
        changed || done.is_some()
    }

    pub fn project_conversation_search(&mut self) {
        let mut rows: Vec<_> = self
            .conversation_search
            .found
            .keys()
            .filter_map(|id| self.by_id.get(id).copied())
            .filter(|&i| {
                let s = &self.sessions[i];
                self.list_session_visible(s, true)
            })
            .collect();
        rows.sort_unstable_by_key(|&i| (std::cmp::Reverse(self.sessions[i].last_active_ms), &self.sessions[i].id));
        let scroll = self.sections.scroll;
        self.sections = Sections::new(self.sections.view, ROW_H);
        self.row_locations.clear();
        self.groups.clear();
        if !rows.is_empty() {
            self.sections.add_group(rows.len(), None);
            for (r, &i) in rows.iter().enumerate() {
                let hits = &self.conversation_search.found[&self.sessions[i].id];
                self.sections
                    .set_height(r, 40.0 + SNIPPET_LINE_H * (hits.shown.len() + usize::from(hits.more > 0)) as f32);
                self.row_locations.insert(i, (0, r));
            }
            self.groups.push(ViewGroup { name: String::new(), key: String::new(), rows });
        }
        self.sections.scroll = self.sections.clamp_scroll(scroll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    fn demo() -> AppState {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        app
    }

    fn finish(app: &mut AppState) {
        let limit = Instant::now() + Duration::from_secs(5);
        while app.conversation_search.worker.is_some() {
            app.take_conversation_search();
            assert!(Instant::now() < limit, "search never finished");
            std::thread::yield_now();
        }
    }

    #[test]
    fn demo_worker_debounces_and_projects_newest_first_with_capped_snippets() {
        let mut app = demo();
        let now = Instant::now();
        app.search.insert("WIDTH splitter");
        app.toggle_conversation_search(now);
        assert!(!app.start_conversation_search(now + PAUSE / 2));
        assert!(app.groups.is_empty() && app.selected.is_none());
        assert!(app.start_conversation_search(now + PAUSE));
        finish(&mut app);
        let rows = &app.groups[0].rows;
        assert_eq!(rows.len(), 2);
        let (first, second) = (&app.sessions[rows[0]], &app.sessions[rows[1]]);
        assert!(first.last_active_ms > second.last_active_ms);
        let hits = app.conversation_search.hits(&first.id).unwrap();
        assert_eq!((hits.shown.len(), hits.more), (3, 2));
        assert_eq!(app.selected.as_ref(), Some(&first.id));
        let second_id = second.id.clone();
        assert!(crate::list::key(&mut app, &mdshared_ui::keys::KeyName::Down));
        assert_eq!(app.selected.as_ref(), Some(&second_id));
    }

    #[test]
    fn folder_and_other_filters_narrow_which_sessions_are_scanned() {
        let mut app = demo();
        let now = Instant::now();
        let found = |app: &mut AppState, text: &str| {
            app.search.set_text(text);
            app.restart_conversation_search(now);
            app.start_conversation_search(now + PAUSE);
            finish(app);
            let mut ids: Vec<String> = app.conversation_search.found.keys().cloned().collect();
            ids.sort();
            ids
        };
        app.search.insert("splitter");
        app.toggle_conversation_search(now);
        let all = found(&mut app, "splitter");
        assert_eq!(all.len(), 2);
        let folder = folder_name(&app.sessions[app.by_id[&all[0]]].cwd);
        let narrowed = found(&mut app, &format!("in:{folder} splitter"));
        assert!(narrowed.contains(&all[0]) && narrowed.iter().all(|id| all.contains(id)));
        assert!(narrowed.iter().all(|id| folder_name(&app.sessions[app.by_id[id]].cwd) == folder));
        assert!(found(&mut app, "folder:no-such-folder splitter").is_empty());
        assert!(found(&mut app, "branch:no-such-branch splitter").is_empty());
        assert_eq!(found(&mut app, "prompt:splitter"), all, "prompt: is just a word here");
        // Spaced non-folder filters still supply a search word if none was typed.
        assert_eq!(found(&mut app, "name: splitter"), all);
        assert_eq!(found(&mut app, "branch: splitter"), all);
        assert!(app.conversation_search.status("name: splitter", 0) != "Add a word to look for in these sessions");
        // With another word, the spaced form is a filter again.
        assert!(found(&mut app, "folder: no-such-folder splitter").is_empty());
        assert_eq!(found(&mut app, &format!("in: {folder} splitter")), narrowed);
    }

    #[test]
    fn only_a_real_filter_asks_for_a_word_and_neither_empty_state_schedules_a_scan() {
        let mut app = demo();
        let now = Instant::now();
        app.toggle_conversation_search(now);
        for (text, status) in [
            ("", "Type to search prompts and replies"),
            ("title: ", "Type to search prompts and replies"),
            ("''", "Type to search prompts and replies"),
            ("\"", "Type to search prompts and replies"),
            ("in: \" \"", "Type to search prompts and replies"),
            ("name:code-review", "Add a word to look for in these sessions"),
            ("in:cornell", "Add a word to look for in these sessions"),
            ("in: cornell", "Add a word to look for in these sessions"),
            ("in: cornell title: ", "Add a word to look for in these sessions"),
        ] {
            app.search.set_text(text);
            app.restart_conversation_search(now);
            assert!(app.conversation_search.due.is_none(), "{text:?}");
            assert!(!app.start_conversation_search(now + PAUSE), "{text:?}");
            assert_eq!(app.conversation_search.status(text, 0), status, "{text:?}");
        }
        app.search.set_text("in: cornell splitter");
        app.restart_conversation_search(now);
        assert_eq!(app.conversation_search.due, Some(now + PAUSE));
    }

    #[test]
    fn the_lists_offer_carries_the_typed_filters_into_conversations() {
        let mut app = demo();
        app.search.set_text("in:nowhere-at-all caustica");
        app.after_search();
        assert!(app.offers_conversation_search());
        app.toggle_conversation_search(Instant::now());
        assert_eq!(app.search.text(), "in:nowhere-at-all caustica");
        assert_eq!(app.lit_field(), Some(Some(crate::list::search::Field::Folder)));
    }

    #[test]
    fn clearing_and_retyping_discards_the_old_workers_mailbox() {
        let mut app = demo();
        let now = Instant::now();
        app.search.insert("regression");
        app.toggle_conversation_search(now);
        assert!(app.start_conversation_search(now + PAUSE));
        app.search.clear();
        app.restart_conversation_search(now + PAUSE);
        assert!(app.conversation_search.worker.is_none() && app.conversation_search.due.is_none());
        app.search.insert("not-in-the-fixture");
        app.restart_conversation_search(now + PAUSE);
        assert!(app.start_conversation_search(now + PAUSE * 2));
        finish(&mut app);
        assert!(app.conversation_search.found.is_empty());
    }
}
