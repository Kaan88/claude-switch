//! List projection and app-owned marks. No drawing.

use std::time::{Duration, Instant};

use claude_switch_core::grouping::Mode;
use claude_switch_core::sessions::{folder_key, folder_name, group_by_folder};
use claude_switch_core::{Running, Session, clock};
use mdshared_ui::sections::Sections;

use crate::list::model::{self, Filter, Flags};
use crate::source::{ActivityScan, Source};
use crate::state::{AppState, HEAD_H, ROW_H};
use crate::tabs::Tab;

/// How long a failed save of marks that must not be lost waits before it is tried again.
pub const MARKS_RETRY: Duration = Duration::from_secs(5);
/// How many times such a save is tried again before it waits for the next save or the exit.
pub const MARKS_RETRIES: u8 = 3;
/// How long the save that takes a key off the disk waits once those tries are used up. It never
/// gives up; it only gets slower, as each failure is shown.
const MARKS_KEY_RETRY: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests;

/// A save of the marks on the writer thread: the marks as handed over, and its result (the copy
/// as the save left it, and whether it was written).
pub(crate) struct MarksJob {
    sent: claude_switch_core::marks::Marks,
    ticket: crate::save_queue::Ticket<(claude_switch_core::marks::Marks, Result<(), claude_switch_core::Refusal>)>,
    /// Another save was asked for while this one ran: it follows once this one is applied.
    again: bool,
}

pub struct UndoHide {
    pub key: String,
    pub folder: bool,
    pub until: Instant,
}

/// The list shows white space runs as one space.
fn same_name(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

impl AppState {
    pub fn title_of<'a>(&'a self, session: &'a Session) -> &'a str {
        self.marks.name(&session.id).unwrap_or(&session.title)
    }

    /// The name the user gave session `id`, where Switch knows it was the user: renamed in Switch, or
    /// typed when it was handed over. A `custom-title` in a Claude Code transcript does not tell, as
    /// Switch hands Claude Code suggested names too; in a native one nobody else writes it.
    pub(crate) fn given_name(&self, id: &str) -> Option<String> {
        let listed = self.by_id.get(id).and_then(|&i| self.sessions.get(i));
        // A name only Claude Code was told holds until Claude Code has another.
        let holds =
            |name: &&str| self.marks.name(id).is_some() || listed.is_none_or(|s| !s.named || same_name(&s.title, name));
        let open = || self.native_session(self.native_tab_of(id)?.id)?.user_title();
        let native = || listed.filter(|s| s.is_native() && s.named).map(|s| s.title.clone());
        self.marks.given_name(id).filter(holds).map(str::to_owned).or_else(open).or_else(native)
    }

    /// Whether `name`, which goes on from session `from` shown as `title`, is the user's: another than
    /// the one suggested, or the one he gave `from`.
    pub(crate) fn hands_on_given_name(&self, from: &str, title: &str, name: &str) -> bool {
        use crate::compact_open::names::suggest;
        name != suggest(title) || self.given_name(from).is_some_and(|given| same_name(&suggest(&given), name))
    }

    /// Whether the user gave session `id` the name `title`, which a copy of it takes over.
    pub(crate) fn is_given_name(&self, id: &str, title: &str) -> bool {
        self.given_name(id).is_some_and(|given| same_name(&given, title))
    }

    pub fn hidden_session(&self, s: &Session) -> bool {
        self.marks.hidden(&s.id) || self.marks.folder_hidden(&folder_key(&s.cwd))
    }

    pub fn listed(&self, s: &Session) -> bool {
        !self.is_archived(s)
            && (self.config.show_archived || !s.archived)
            && (self.config.show_workers || !s.worker)
            && (self.config.show_hidden || !self.hidden_session(s))
    }

    pub fn row_flags(&self, s: &Session) -> Flags {
        let (running, working, waiting) = if s.is_native() {
            if let Some(tab) = self.native_tab_of(&s.id) {
                let working =
                    tab.opencode_chat.as_ref().is_some_and(|chat| chat.running() || chat.background_running())
                        || self.native_lives.get(&tab.id).is_some_and(crate::native_chat_tab::Live::writing);
                let waiting = tab.opencode_chat.as_ref().is_some_and(|chat| {
                    chat.attention_status().is_some_and(|st| !st.asks.is_empty())
                        || (!chat.running() && !chat.background_running() && s.turn_ended)
                });
                (true, working, waiting)
            } else {
                let locked = self.native_locked.contains_key(&s.id);
                (locked, locked && !s.turn_ended, locked && s.turn_ended)
            }
        } else {
            let running =
                self.running_ids.contains(&s.id) || self.tabs.by_session(&s.id, |tab| tab.term.running()).is_some();
            (running, running && !s.turn_ended, running && s.turn_ended)
        };
        Flags {
            running,
            working,
            waiting,
            pinned: self.marks.pinned(&s.id),
            unseen: self.marks.unseen(&s.id, s.transcript_ms),
            hidden: self.hidden_session(s),
        }
    }

    pub fn index_running(&mut self) {
        self.running_ids = self.running.iter().map(|r| r.session_id.clone()).collect();
        crate::keytrace::time("identify_tabs", || self.identify_tabs());
        self.sync_duplicates_dialog();
    }

    fn update_running(
        &mut self,
        running: Vec<Running>,
        live: impl Fn(&Tab) -> bool,
        identify: impl FnOnce(&mut Self) -> bool,
    ) -> bool {
        let running_changed = self.running != running;
        self.running = running;
        let seen = self.take_running_scan_ms();
        self.note_running_seen(None, seen);
        if running_changed {
            self.running_ids = self.running.iter().map(|r| r.session_id.clone()).collect();
        } else {
            // Every record was read by this scan and is as when each tab was last identified: a
            // tab whose own process's record still names its session had it named at the scan,
            // and a later move to another session (`/resume`) comes after it.
            let named: Vec<(usize, i64)> = self
                .tabs
                .list
                .iter()
                .enumerate()
                .filter_map(|(i, tab)| Some((i, self.own_record_seen(tab)?)))
                .collect();
            for (i, at) in named {
                if let Some(pane) = self.tabs.list[i].pane.as_mut() {
                    pane.note_named(at);
                }
            }
        }
        // The Claude Code version of a tab's new process, and one whose record was not written
        // yet at the last look (`cc_update::versions`).
        self.cc_note_versions();
        let changed = if running_changed
            || self.tabs.list.iter().any(|tab| live(tab) && tab.needs_identity() || tab.lost_unsettled())
        {
            identify(self) || running_changed
        } else {
            false
        };
        if changed {
            self.sync_duplicates_dialog();
        }
        changed
    }

    pub fn apply_activity(&mut self, mut activity: ActivityScan) -> bool {
        if let Some(processes) = activity.processes.take() {
            self.restore.processes = Some(processes);
        }
        let mut changed = self.update_running(activity.running, |tab| tab.term.running(), Self::identify_tabs);
        if self.native_locked != activity.native_locked {
            self.native_locked = activity.native_locked;
            changed = true;
        }
        if !changed {
            changed |= self.verify_external_owners();
        }
        if self.restore.external_owners.verified_forks(&self.running).any(|(_, _, r)| !self.by_id.contains_key(&r.copy))
            || changed
                && self.tabs.list.iter().filter_map(|tab| tab.resume_id.as_ref()).any(|id| !self.by_id.contains_key(id))
        {
            self.refresh(Instant::now());
        }
        let mut updated = false;
        let mut selected_updated = false;
        for update in activity.updates {
            if let Some(&i) = self.by_id.get(&update.id) {
                let s = &mut self.sessions[i];
                // A full scan may have applied while this poll was in flight.
                if s.file != update.file || self.grouping.transcript_stamps.get(&update.id) != Some(&update.previous) {
                    continue;
                }
                let at = update.stamp.modified_ms();
                s.transcript_ms = at;
                s.bytes = update.stamp.size();
                s.last_active_ms = s.last_active_ms.max(at);
                s.last_prompt = update.prompt;
                s.turn_ended = update.ended;
                if let Some(on) = update.code_mode {
                    s.code_mode = on;
                }
                if let Some(owner) = update.owner {
                    s.owner_uuid = owner;
                }
                updated = true;
                selected_updated |= self.selected.as_ref() == Some(&update.id);
                self.grouping.transcript_stamps.insert(update.id.clone(), update.stamp);
                self.grouping.transcript_tails.insert(update.id, update.tail_check);
            }
        }
        if updated {
            self.follow_started_owners();
            self.all_groups = group_by_folder(&self.sessions);
            if selected_updated && let Some(id) = self.selected.clone() {
                self.load_details(&id, true);
            }
            changed = true;
        }
        if changed {
            self.see_shown();
        }
        let now = crate::list::now_ms();
        let offset = clock::local_offset_minutes();
        let date_changed =
            self.list_mode() == Mode::Recent && self.recent_local_day != Some((model::local_day(now, offset), offset));
        if changed || date_changed {
            self.rebuild_view_at(now, offset);
        }
        self.start_handed_over_cleanup();
        changed || date_changed
    }

    pub fn rebuild_view(&mut self) {
        self.rebuild_view_at(crate::list::now_ms(), clock::local_offset_minutes());
    }

    fn rebuild_view_at(&mut self, now: u64, offset: i32) {
        self.recent_local_day = Some((model::local_day(now, offset), offset));
        self.archive_count = self.sessions.iter().filter(|s| self.is_archived(s)).count();
        self.archive_picks.retain(|id| self.by_id.contains_key(id) && self.marks.archived_at(id).is_some());
        if self.filter == Filter::Archived && self.archive_count == 0 {
            self.filter = Filter::All;
        }
        let no_query = crate::list::search::is_blank(self.search.text());
        if self.conversation_search.on && (self.filter != Filter::Archived || !no_query) {
            self.project_conversation_search();
            return;
        }
        let groups = self.project_groups(now, offset);
        let scroll = self.sections.scroll;
        self.sections = Sections::new(self.sections.view, ROW_H);
        self.row_locations.clear();
        for (k, g) in groups.iter().enumerate() {
            self.sections.add_group(g.rows.len(), (!g.key.starts_with("thread:")).then_some(HEAD_H));
            self.sections.set_collapsed(k, no_query && self.collapsed.contains(&g.key));
            self.row_locations.extend(g.rows.iter().enumerate().map(|(r, &i)| (i, (k, r))));
        }
        self.groups = groups;
        self.sections.scroll = self.sections.clamp_scroll(scroll);
    }

    /// Saves the marks. While `marks_retries` is set (marks that must not be lost, such as a
    /// handover's links), a failed save stays in memory and is tried again a little later (the
    /// exit saves too while a retry is pending); after that, the next save of any kind carries it.
    ///
    /// This writes on this thread, after a save still under way on the writer thread: it is for
    /// an edit whose result is needed now (it is undone when not saved). The timer's and the
    /// scan's saves use [`Self::save_marks_soon`].
    pub fn save_marks(&mut self) -> bool {
        self.drain_marks();
        self.marks_flush_at = None;
        let saved = self.write_marks();
        self.marks_saved(saved);
        saved
    }

    fn marks_saved(&mut self, saved: bool) {
        if saved {
            self.marks_retries = 0;
            self.marks_hold_key = false;
        } else if self.marks_retries > 0 {
            self.marks_retries -= 1;
            self.marks_flush_at = Some(Instant::now() + MARKS_RETRY);
        } else if self.marks_hold_key {
            self.marks_flush_at = Some(Instant::now() + MARKS_KEY_RETRY);
        }
    }

    /// Saves the marks on the writer thread (`save_queue`): the timer's save (a session seen, a
    /// retry) and the scan's prune, which no one waits for. The result is applied at the wake its
    /// end sends ([`Self::collect_marks`]); changes made meanwhile stay and are saved next.
    pub fn save_marks_soon(&mut self) {
        let Source::Real(roots) = &self.source else {
            self.save_marks();
            return;
        };
        if self.marks_read_only {
            // Says so; writes nothing.
            self.save_marks();
            return;
        }
        let roots = roots.clone();
        self.marks_flush_at = None;
        self.collect_marks();
        if let Some(job) = &mut self.marks_job {
            job.again = true;
            return;
        }
        let sent = self.marks.clone();
        let mut saving = sent.clone();
        let ticket = crate::save_queue::submit(self.wake_fn(), move || {
            let result = saving.save(&roots);
            (saving, result)
        });
        self.marks_job = Some(MarksJob { sent, ticket, again: false });
        if crate::save_queue::inline() {
            self.collect_marks();
        }
    }

    /// Applies a save of the marks that has ended on the writer thread. True when something was
    /// shown.
    pub fn collect_marks(&mut self) -> bool {
        let Some(job) = &self.marks_job else { return false };
        let done = match job.ticket.poll() {
            crate::save_queue::Poll::Pending => return false,
            crate::save_queue::Poll::Done(done) => Some(done),
            crate::save_queue::Poll::Lost => None,
        };
        let job = self.marks_job.take().expect("checked above");
        self.marks_applied(job.sent, done, job.again)
    }

    /// Waits for a save of the marks still under way and applies it (before a save on this
    /// thread, and at the exit).
    pub fn drain_marks(&mut self) {
        // A save asked for while one ran follows it: wait for that one too.
        while let Some(job) = self.marks_job.take() {
            let done = job.ticket.wait();
            self.marks_applied(job.sent, done, job.again);
        }
    }

    fn marks_applied(
        &mut self,
        sent: claude_switch_core::marks::Marks,
        done: Option<(claude_switch_core::marks::Marks, Result<(), claude_switch_core::Refusal>)>,
        again: bool,
    ) -> bool {
        let shown = match done {
            Some((saved, result)) => {
                self.marks.adopt(&sent, saved);
                let error = result.err();
                let shown = error.is_some();
                if let Some(e) = error {
                    self.error("Could not save session marks", e.to_string());
                }
                self.marks_saved(!shown);
                shown
            }
            // The save ended without a result: the changes are still here, tried again shortly.
            None => {
                self.marks_flush_at = Some(Instant::now() + MARKS_RETRY);
                false
            }
        };
        if again && self.marks_flush_at.is_none() {
            self.save_marks_soon();
        }
        shown
    }

    fn write_marks(&mut self) -> bool {
        if let Source::Real(roots) = &self.source {
            if self.marks_read_only {
                self.warn(
                    "Could not save session marks",
                    "marks.json is read-only in this window. Restart after repairing it.".into(),
                );
                return false;
            } else if let Err(e) = self.marks.save(roots) {
                self.error("Could not save session marks", e.to_string());
                return false;
            }
        }
        true
    }

    pub fn prune_marks(&mut self, hidden: &crate::duplicates::HiddenRows) {
        if self.source.is_demo() || self.marks_read_only {
            return;
        }
        let Ok(hidden) = hidden else { return };
        let hidden_paths: Vec<_> = hidden
            .iter()
            .filter_map(|entry| {
                let id = entry.record.session_id()?;
                (!self.by_id.contains_key(id)).then(|| (id, entry.record.project.join(&entry.record.original)))
            })
            .collect();
        let present = self.sessions.iter().map(|s| (s.id.as_str(), s.file.as_path()));
        if self
            .marks
            .prune(present.chain(hidden_paths.iter().map(|(id, file)| (*id, file.as_path()))), crate::list::now_ms())
        {
            self.save_marks_soon();
        }
    }

    pub fn see_shown(&mut self) {
        if self.tabs.workers_shown() || !self.window_focused || self.marks_read_only {
            return;
        }
        let id = if self.terminal_shown() {
            self.tabs.shown().and_then(|tab| {
                if let Some(native) = &tab.native {
                    Some(native.session.as_str())
                } else if !tab.needs_identity() {
                    tab.session.as_deref()
                } else {
                    None
                }
            })
        } else {
            self.selected.as_deref()
        };
        let Some(s) = id.and_then(|id| self.by_id.get(id)).map(|&i| &self.sessions[i]) else { return };
        if self.marks.see(&s.id, &s.file, s.transcript_ms) {
            if !self.source.is_demo() {
                self.marks_flush_at = Some(Instant::now() + Duration::from_millis(650));
            }
            if self.filter == Filter::Unseen {
                self.rebuild_view();
            }
        }
    }

    /// Whether the session's mark now carries `name` (blank: no custom name).
    pub fn rename_session(&mut self, id: &str, name: &str) -> bool {
        let Some(&i) = self.by_id.get(id) else {
            if let Some(file) = self.native_transcript(id) {
                if self.edit_marks(|st| st.marks.rename(id, &file, name)) {
                    self.rebuild_view();
                }
                return self.marks.name(id).unwrap_or_default() == name.trim();
            }
            return false;
        };
        if self.edit_marks(|st| st.marks.rename(id, &st.sessions[i].file, name)) {
            self.rebuild_view();
        }
        self.marks.name(id).unwrap_or_default() == name.trim()
    }

    /// Remembers that session `id` works in `folder` now (`Marks::folder`) and lists it there.
    /// False when the mark could not be saved.
    pub(crate) fn set_session_folder(&mut self, id: &str, folder: &std::path::Path) -> bool {
        let Some(&i) = self.by_id.get(id) else { return false };
        if !self.edit_marks(|st| st.marks.set_folder(id, &st.sessions[i].file.clone(), folder)) {
            return false;
        }
        self.sessions[i].cwd = folder.to_path_buf();
        self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
        self.rebuild_view();
        true
    }

    pub fn toggle_pin(&mut self, i: usize) {
        let Some(s) = self.sessions.get(i) else { return };
        if self.is_archived(s) {
            return;
        }
        let pin = !self.marks.pinned(&s.id);
        if self.edit_marks(|st| {
            let s = &st.sessions[i];
            st.marks.pin(&s.id, &s.file, pin)
        }) {
            self.rebuild_view();
        }
    }

    pub(crate) fn edit_marks(&mut self, edit: impl FnOnce(&mut Self) -> bool) -> bool {
        self.drain_marks();
        let previous = self.marks.clone();
        let flush = self.marks_flush_at;
        if !edit(self) {
            return false;
        }
        if self.save_marks() {
            // A request for a chat's name may be out: its answer must find the user's.
            self.tell_native_names();
            return true;
        }
        self.marks = previous;
        self.marks_flush_at = self.marks_flush_at.or(flush);
        false
    }

    pub fn toggle_hidden(&mut self, now: Instant, folder: bool) {
        let Some(s) = self.selected.as_ref().and_then(|id| self.by_id.get(id)).map(|&i| &self.sessions[i]) else {
            return;
        };
        let key = if folder { folder_key(&s.cwd) } else { s.id.clone() };
        let hide = if folder { !self.marks.folder_hidden(&key) } else { !self.marks.hidden(&key) };
        self.set_hidden(now, &key, folder, hide);
    }

    pub fn hide_from_keyboard(&mut self, now: Instant) {
        if let Some(s) = self.selected_session()
            && !self.hidden_session(s)
        {
            let key = s.id.clone();
            self.set_hidden(now, &key, false, true);
        }
    }

    pub fn toggle_group_hidden(&mut self, now: Instant, key: String) {
        let hide = !self.marks.folder_hidden(&key);
        self.set_hidden(now, &key, true, hide);
    }

    pub(crate) fn set_hidden(&mut self, now: Instant, key: &str, folder: bool, hide: bool) -> bool {
        let saved = self.edit_marks(|st| {
            if folder {
                st.marks.hide_folder(key, hide)
            } else if let Some(&i) = st.by_id.get(key) {
                st.marks.hide(key, &st.sessions[i].file, hide)
            } else {
                false
            }
        });
        if saved {
            self.rebuild_view();
            if self.selected.as_deref().is_some_and(|id| self.entry_of(id).is_none()) {
                if self.filter == Filter::Unseen {
                    self.selected = None;
                    self.details_reader = None;
                    self.session_size.cancel();
                    self.cancel_related();
                } else {
                    self.select_first();
                }
            }
            if hide {
                self.undo_hide = Some(UndoHide { key: key.into(), folder, until: now + Duration::from_secs(6) });
            }
        }
        saved
    }

    pub fn undo_hidden(&mut self, now: Instant) {
        let Some(undo) = self.undo_hide.take().filter(|u| u.until >= now) else { return };
        let hidden = if undo.folder {
            self.marks.folder_hidden(&undo.key)
        } else {
            self.by_id.contains_key(&undo.key) && self.marks.hidden(&undo.key)
        };
        if hidden && !self.set_hidden(now, &undo.key, undo.folder, false) {
            self.undo_hide = Some(undo);
        }
    }
}

pub fn folder_label(s: &Session) -> String {
    folder_name(&s.cwd)
}
