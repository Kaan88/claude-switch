//! Periodic background cleanup of handed-over sessions once their successor is done.
//!
//! Runs off the window thread via [`mdshared_app::job::Job`] when a full scan or periodic poll
//! finishes and `config.compact.cleanup_handed_over` is on. Uses
//! [`claude_switch_core::handed_over::cleanup`] (which reuses Delete session's checks and Recycle
//! Bin path) and shows one short toast for all sessions removed in a pass.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use claude_switch_core::handed_over::{self, Entry, Report};
use claude_switch_core::sessions::Stamp;
use mdshared_app::job::Job;

use crate::source::Source;
use crate::state::AppState;

/// Fingerprint of a skipped handed-over session so a failed or permanent check is not retried
/// in a tight loop until the session's state changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SkipKey {
    original_stamp: Option<Stamp>,
    successor_id: String,
    successor_handed_over_to: Option<String>,
}

#[derive(Default)]
pub struct State {
    job: Option<Job<(Report, HashMap<String, SkipKey>)>>,
    skipped: HashMap<String, SkipKey>,
}

impl State {
    pub fn clear_skipped(&mut self) {
        self.skipped.clear();
    }

    #[cfg(test)]
    pub fn running(&self) -> bool {
        self.job.is_some()
    }
}

/// Short notice for the number of handed-over sessions moved to the Recycle Bin in one pass.
pub(crate) fn removed_notice(count: usize) -> String {
    if count == 1 {
        "Removed 1 handed-over session; it is in the Recycle Bin".to_owned()
    } else {
        format!("Removed {count} handed-over sessions; they are in the Recycle Bin")
    }
}

impl AppState {
    /// Session ids currently held by an open/sleeping/deferred tab, a pending restore request, or
    /// an in-progress handover in this window (lowercased).
    fn handed_over_busy_tabs(&self) -> HashSet<String> {
        let mut busy = HashSet::new();
        for t in &self.tabs.list {
            let active = t.any_running() || t.waiting_to_resume() || (self.source.is_demo() && t.term.ended.is_none());
            if active {
                if let Some(id) = &t.session {
                    busy.insert(id.to_ascii_lowercase());
                }
                if let Some(id) = &t.resume_id {
                    busy.insert(id.to_ascii_lowercase());
                }
                if let Some(id) = t.stream.as_ref().and_then(|s| s.waiting_resume_id()) {
                    busy.insert(id.to_ascii_lowercase());
                }
            }
            if let Some(sid) = t.native_session_id() {
                busy.insert(sid.to_ascii_lowercase());
            }
            if let Some(ip) = &t.in_place {
                busy.insert(ip.from_session.to_ascii_lowercase());
                if let Some(link) = &ip.linked {
                    busy.insert(link.new.to_ascii_lowercase());
                }
            }
        }
        for id in self.restore.protected_session_ids() {
            busy.insert(id.to_ascii_lowercase());
        }
        for (id, job) in &self.compact.launched {
            busy.insert(id.to_ascii_lowercase());
            busy.insert(job.parent.to_ascii_lowercase());
        }
        busy
    }

    /// Starts a background cleanup pass when the setting is on and at least one handed-over
    /// session looks eligible. Does nothing on the window thread if there are no candidates.
    pub(crate) fn start_handed_over_cleanup(&mut self) {
        if !self.config.compact.cleanup_handed_over
            || self.config_damaged
            || !self.scanned
            || !self.scan_complete
            || self.autosave.unread
            || self.handed_over_cleanup.job.is_some()
            || self.marks_job.is_some()
        {
            return;
        }
        let Source::Real(roots) = &self.source else { return };
        let open_tab_ids = self.handed_over_busy_tabs();
        let mut running_lower: HashSet<String> = self.running_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
        for id in self.native_locked.keys() {
            running_lower.insert(id.to_ascii_lowercase());
        }

        let mut skip_keys = HashMap::new();
        for s in &self.sessions {
            // Native handovers NEVER auto-delete originals (reversible Archive only).
            if s.is_native() {
                continue;
            }
            let Some(succ) = self.marks.handed_over_to(&s.id) else { continue };
            if claude_switch_core::native_lock::valid_native_id(succ) {
                continue;
            }
            let o_key = s.id.to_ascii_lowercase();
            let s_key = succ.to_ascii_lowercase();
            if self.marks.pinned(&s.id)
                || running_lower.contains(&o_key)
                || open_tab_ids.contains(&o_key)
                || self.ambiguous_ids.contains(&o_key)
            {
                continue;
            }
            if !self.by_id.contains_key(succ) || self.marks.has_pending_handover_pin(succ) {
                continue;
            }
            let succ_handed_over = self.marks.handed_over_to(succ).map(str::to_ascii_lowercase);
            let succ_done = (!running_lower.contains(&s_key) && !open_tab_ids.contains(&s_key))
                || self.marks.handed_over_to(succ).is_some_and(|next| {
                    !next.eq_ignore_ascii_case(&s.id)
                        && !next.eq_ignore_ascii_case(succ)
                        && self.by_id.contains_key(next)
                        && !self.marks.has_pending_handover_pin(next)
                });
            if !succ_done {
                continue;
            }
            let key = SkipKey {
                original_stamp: self.grouping.transcript_stamps.get(&s.id).copied(),
                successor_id: s_key,
                successor_handed_over_to: succ_handed_over,
            };
            if self.handed_over_cleanup.skipped.get(&o_key) == Some(&key) {
                continue;
            }
            skip_keys.insert(o_key, key);
        }
        if skip_keys.is_empty() {
            return;
        }

        let roots = roots.clone();
        let config = self.config.clone();
        let entries = Entry::from_sessions(&self.sessions);
        let ambiguous_ids = self.ambiguous_ids.clone();
        let recycle = Arc::clone(&self.recycle);
        let marks_read_only = self.marks_read_only;

        self.handed_over_cleanup.job = Job::start(self.wake_fn(), move |_, _| {
            let report = handed_over::cleanup(
                &roots,
                &config,
                &entries,
                &running_lower,
                &open_tab_ids,
                &ambiguous_ids,
                recycle.as_ref(),
                marks_read_only,
            );
            (report, skip_keys)
        })
        .ok();
    }

    /// Applies the finished background handed-over cleanup job, if any. True when the UI changed.
    pub(crate) fn take_handed_over_cleanup(&mut self, now: Instant) -> bool {
        let Some(job) = &self.handed_over_cleanup.job else { return false };
        if job.running() {
            return false;
        }
        let result = job.take();
        self.handed_over_cleanup.job = None;
        let Some((report, skip_keys)) = result else { return false };

        for kept in &report.kept {
            if kept.reason.permanent_for_state() {
                eprintln!("claude-switch: handed-over cleanup kept {}: {}", kept.id, kept.reason.text());
                let key = kept.id.to_ascii_lowercase();
                if let Some(sk) = skip_keys.get(&key) {
                    self.handed_over_cleanup.skipped.insert(key, sk.clone());
                }
            }
        }
        let mut unrecyclable_notice: Option<String> = None;
        for failed in &report.failed {
            eprintln!("claude-switch: handed-over cleanup kept {}: {}", failed.id, failed.reason);
            let key = failed.id.to_ascii_lowercase();
            if let Some(sk) = skip_keys.get(&key) {
                self.handed_over_cleanup.skipped.insert(key, sk.clone());
            }
            if failed.reason.contains("cannot go to the Recycle Bin") && unrecyclable_notice.is_none() {
                let title = self
                    .by_id
                    .get(&failed.id)
                    .map(|&i| self.title_of(&self.sessions[i]).to_owned())
                    .unwrap_or_else(|| failed.id.clone());
                unrecyclable_notice =
                    Some(format!("Kept handed-over session \u{201c}{title}\u{201d}: {}", failed.reason));
            }
        }
        let notified = unrecyclable_notice.is_some();
        if let Some(notice) = unrecyclable_notice {
            self.toast(notice, now);
        }

        if report.removed.is_empty() {
            return notified;
        }

        let removed_ids: HashSet<String> = report.removed.iter().map(|r| r.id.clone()).collect();
        for rem in &report.removed {
            if let Some(e) = &rem.folder_error {
                eprintln!("claude-switch: handed-over cleanup {}: folder not moved ({e})", rem.id);
            }
            if let Some(link) = &rem.linked_folder {
                eprintln!(
                    "claude-switch: handed-over cleanup {}: linked folder left in place ({})",
                    rem.id,
                    link.display()
                );
            }
            if let Some(e) = &rem.marks_error {
                eprintln!("claude-switch: handed-over cleanup {}: marks not removed ({e})", rem.id);
            }
            if let Some(e) = &rem.meaning_error {
                eprintln!("claude-switch: handed-over cleanup {}: kept summary not removed ({e})", rem.id);
            }
            self.handed_over_cleanup.skipped.remove(&rem.id.to_ascii_lowercase());
            self.meaning.cache.digests.remove(&rem.id);
            self.meaning.forgotten.lock().unwrap_or_else(|e| e.into_inner()).insert(rem.id.clone());
            if rem.folder_error.is_none() && rem.marks_error.is_none() && rem.meaning_error.is_none() {
                self.forget_closed_request(&rem.id);
            }
            if self.marks_read_only {
                self.marks.forget_or_keep_parent(&rem.id);
            }
        }
        if !self.marks_read_only {
            self.drain_marks();
            if self.refresh_marks().is_err() {
                for id in &removed_ids {
                    self.marks.forget_or_keep_parent(id);
                }
            }
        }

        self.sessions.retain(|s| !removed_ids.contains(&s.id));
        self.by_id = self.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
        for id in &removed_ids {
            self.archive_picks.remove(id);
        }
        if self.selected.as_ref().is_some_and(|id| removed_ids.contains(id)) {
            self.selected = None;
            self.details_reader = None;
        }
        self.rebuild_threads();
        self.rebuild_view();
        if self.selected.is_none() {
            self.select_first();
        }
        self.toast(removed_notice(report.removed.len()), now);
        self.refresh(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use claude_switch_core::delete::FolderBin;
    use claude_switch_core::marks::Marks;
    use claude_switch_core::sessions::Stamp;
    use serde_json::json;

    use super::*;
    use crate::source::Source;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";
    const C: &str = "33333333-3333-4333-8333-333333333333";

    fn turn(kind: &str, uuid: &str, ts: &str) -> String {
        json!({
            "type": kind,
            "uuid": uuid,
            "timestamp": ts,
            "message": { "role": kind, "content": "hi", "stop_reason": (kind == "assistant").then_some("end_turn") }
        })
        .to_string()
    }

    fn wait_cleanup(st: &mut AppState) -> bool {
        let start = Instant::now();
        while st.handed_over_cleanup.running() {
            if st.take_handed_over_cleanup(Instant::now()) {
                return true;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "handed-over cleanup job timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        st.take_handed_over_cleanup(Instant::now())
    }

    fn make_session(st: &AppState, id: &str, file: PathBuf, cwd: PathBuf) -> claude_switch_core::Session {
        let mut s = crate::demo::scan(&st.config).sessions[0].clone();
        s.id = id.into();
        s.file = file;
        s.cwd = cwd;
        s.title = "Work".into();
        s.desktop_id = None;
        s.desktop_account = None;
        s
    }

    #[test]
    fn background_cleanup_removes_pair_shows_one_notice_and_does_not_retry_failures() {
        let dir = crate::testing::Scratch::created("ho-app");
        let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
        let bin = Arc::new(FolderBin::new(dir.join("bin"), dir.to_path_buf()));
        st.recycle = bin.clone();

        let proj = st.config.accounts[0].cli_dir.join("projects").join("C--work");
        std::fs::create_dir_all(&proj).unwrap();

        let fa = proj.join(format!("{A}.jsonl"));
        let fb = proj.join(format!("{B}.jsonl"));
        let fc = proj.join(format!("{C}.jsonl"));
        std::fs::write(&fa, format!("{}\n", turn("user", "u1", "2026-12-14T10:00:00Z"))).unwrap();
        for (file, user, assistant, at) in
            [(&fb, "u2", "a2", "2026-12-14T10:10:00Z"), (&fc, "u3", "a3", "2026-12-14T10:20:00Z")]
        {
            std::fs::write(file, format!("{}\n{}\n", turn("user", user, at), turn("assistant", assistant, at)))
                .unwrap();
        }

        let mut marks = Marks::default();
        let cov_a = handed_over::Coverage::capture(&fa, std::fs::metadata(&fa).unwrap().len(), B, false)
            .unwrap()
            .for_prompt("hi");
        let cov_b = handed_over::Coverage::capture(&fb, std::fs::metadata(&fb).unwrap().len(), C, false)
            .unwrap()
            .for_prompt("hi");
        marks.set_handed_over_to(A, B);
        marks.set_handed_over_coverage(A, &cov_a);
        marks.set_parent(B, A);
        marks.set_handed_over_to(B, C);
        marks.set_handed_over_coverage(B, &cov_b);
        marks.set_parent(C, B);
        marks.save(&roots).unwrap();
        st.marks = marks;

        st.sessions = vec![
            make_session(&st, A, fa.clone(), PathBuf::from("C:/work")),
            make_session(&st, B, fb.clone(), PathBuf::from("C:/work")),
            make_session(&st, C, fc.clone(), PathBuf::from("C:/work")),
        ];
        st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        for s in &st.sessions {
            if let Ok(f) = std::fs::File::open(&s.file)
                && let Some(stamp) = Stamp::of_file(&f)
            {
                st.grouping.transcript_stamps.insert(s.id.clone(), stamp);
            }
        }
        st.scanned = true;
        st.scan_complete = true;

        // With damaged config or incomplete scan, nothing starts (Findings 4 & 5).
        st.config_damaged = true;
        st.start_handed_over_cleanup();
        assert!(!st.handed_over_cleanup.running());
        st.config_damaged = false;

        st.scan_complete = false;
        st.start_handed_over_cleanup();
        assert!(!st.handed_over_cleanup.running());
        st.scan_complete = true;

        // With setting off, nothing starts.
        st.config.compact.cleanup_handed_over = false;
        st.start_handed_over_cleanup();
        assert!(!st.handed_over_cleanup.running());

        // Turn setting on: both A and B are removed (C ended), with one combined notice.
        st.config.compact.cleanup_handed_over = true;
        st.start_handed_over_cleanup();
        assert!(st.handed_over_cleanup.running());
        assert!(wait_cleanup(&mut st));
        assert!(!fa.exists() && !fb.exists() && fc.exists());
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.sessions[0].id, C);
        assert!(
            st.toasts.find(|t| t == "Removed 2 handed-over sessions; they are in the Recycle Bin").is_some(),
            "expected combined notice"
        );
    }

    #[test]
    fn deferred_stream_tab_and_pending_restore_are_protected_from_cleanup() {
        let dir = crate::testing::Scratch::created("ho-deferred-tab");
        let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
        let mut st = AppState::new(Source::Real(roots), Some(false), Default::default());
        // A deferred JSON/stream tab (waiting_to_resume) protects its session & resume_id.
        let tab = st.tabs.open(
            crate::tabs::NewTab { label: "S".into(), color: [0; 3], session: Some(B.into()), account: None },
            crate::term::Term::empty((80, 24)),
        );
        let spawn = claude_switch_stream::child::Spawn {
            program: PathBuf::from("claude"),
            exec_program: None,
            args: Vec::new(),
            cwd: Some(dir.to_path_buf()),
            env: Vec::new(),
            env_remove: Vec::new(),
        };
        let stream =
            crate::stream_tab::StreamTab::waiting(spawn, dir.to_path_buf(), Some(B.into()), None, Some("main"));
        let tab_ref = st.tabs.get_mut(tab).unwrap();
        tab_ref.resume_id = Some(C.into());
        tab_ref.stream = Some(stream);
        assert!(tab_ref.waiting_to_resume());
        let busy = st.handed_over_busy_tabs();
        assert!(busy.contains(&B.to_ascii_lowercase()));
        assert!(busy.contains(&C.to_ascii_lowercase()));
        assert!(st.delete_block(B) == Some("Open in a tab"));
    }

    #[test]
    fn notice_wording_singular_and_plural() {
        assert_eq!(removed_notice(1), "Removed 1 handed-over session; it is in the Recycle Bin");
        assert_eq!(removed_notice(2), "Removed 2 handed-over sessions; they are in the Recycle Bin");
    }
}
