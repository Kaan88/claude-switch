//! Undo for an account copy that Switch started without a question, because the user picked the
//! account by name ("Open as…"). While the note stands the copy is not adopted, so the original
//! is neither marked nor moved. Undo closes the copy's tab and moves the copy to the Recycle Bin,
//! but only a copy that holds nothing its original does not: checked before the tab closes, and
//! again under the delete lock.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_core::App;
use mdshared_app::job::Job;
use mdshared_ui::gfx::{Face, Painter, Rect};

use crate::state::{AppState, Target};

/// How long the note offers Undo.
const OFFERED: Duration = Duration::from_secs(15);
/// How long a copy may take to end after its tab closed.
const ENDING: Duration = Duration::from_secs(30);
const LOOK: Duration = Duration::from_secs(1);
const USED: &str = "Not undone: the copy already has new messages";
const UNSENT: &str = "Not undone: the tab holds a message you have not sent";
pub(crate) const KEPT_USED: &str = "The copy has new messages. Nothing was deleted.";

type FolderDefault = Option<(Option<String>, App)>;

pub(crate) struct CopyUndo {
    pub(crate) tab: u64,
    original: String,
    copy: String,
    text: String,
    until: Instant,
    /// The folder's default as it was before the copy became it.
    folder: Option<(String, FolderDefault)>,
    check: Option<Job<bool>>,
}

/// A copy whose tab Undo closed, deleted once its Claude Code ended.
pub(crate) struct CopyRemoval {
    original: PathBuf,
    copy: String,
    file: PathBuf,
    title: String,
    next: Instant,
    until: Instant,
}

/// What a record adds to a conversation: a message by its id, a queued message by its content.
/// `Err` for a message that cannot be told apart.
fn message(record: &serde_json::Value) -> Result<Option<String>, ()> {
    match record["type"].as_str() {
        Some("user" | "assistant") => record["uuid"].as_str().map(|id| Some(id.to_owned())).ok_or(()),
        Some("queue-operation") => {
            Ok(Some(format!("{} {} {}", record["operation"], record["timestamp"], record["content"])))
        }
        _ => Ok(None),
    }
}

fn messages(file: &Path) -> Option<HashSet<String>> {
    let bytes = claude_switch_core::read_bounded(file, crate::account_copy::READ).ok()?;
    let mut found = HashSet::new();
    for line in bytes.split(|&b| b == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
        found.extend(message(&serde_json::from_slice(line).ok()?).ok()?);
    }
    Some(found)
}

/// Whether `copy` holds no message that `original` does not. Anything unreadable counts as new.
pub(crate) fn nothing_new(original: &Path, copy: &Path) -> bool {
    match std::fs::symlink_metadata(copy) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(_) => messages(copy)
            .is_some_and(|new| new.is_empty() || messages(original).is_some_and(|old| new.is_subset(&old))),
    }
}

impl AppState {
    /// The folder default before a copy of a session in `cwd` starts, for Undo.
    pub(crate) fn folder_default_before(&self, cwd: &Path) -> Option<(String, FolderDefault)> {
        let key = claude_switch_core::sessions::folder_key(cwd);
        let before = self.marks.folder_default_parts(&key).map(|(account, app)| (account.map(str::to_owned), app));
        Some((key, before))
    }

    /// Says that tab `tab` continues `original` in a copy, with Undo.
    pub(crate) fn offer_copy_undo(
        &mut self,
        now: Instant,
        tab: u64,
        original: &str,
        app: App,
        folder: Option<(String, FolderDefault)>,
    ) {
        let Some(t) = self.tabs.get(tab) else { return };
        let (Some(approval), Some(account)) = (&t.resume_approval, &t.account) else { return };
        let copy = approval.session.clone();
        let title = self.by_id.get(original).map_or("The session", |&i| self.title_of(&self.sessions[i]));
        let mut short: String = title.chars().take(40).collect();
        if short.len() < title.len() {
            short.push('…');
        }
        let place = if app == App::Desktop { " in the CLI" } else { "" };
        let text = format!("“{short}” continues as {} in a copy{place}", self.account_name(account));
        self.copy_undos.retain(|u| u.tab != tab);
        self.copy_undos.push(CopyUndo {
            tab,
            original: original.to_owned(),
            copy,
            text,
            until: now + OFFERED,
            folder,
            check: None,
        });
    }

    /// The copy in `tab` waits for its note to go before it takes the original's place.
    pub(crate) fn copy_undo_stands(undos: &[CopyUndo], tab: u64) -> bool {
        undos.iter().any(|u| u.tab == tab)
    }

    pub(crate) fn copy_undo_deadline(&self) -> Option<Instant> {
        let notes = self.copy_undos.iter().filter(|u| u.check.is_none()).map(|u| u.until);
        notes.chain(self.copy_removals.iter().map(|r| r.next)).min()
    }

    /// The tab still runs the copy, and why Undo would lose something in it.
    fn copy_tab(&self, undo: &CopyUndo) -> Option<Option<&'static str>> {
        let tab = self.tabs.get(undo.tab)?;
        let session = tab.session.as_ref().or(tab.resume_approval.as_ref().map(|a| &a.session));
        if session != Some(&undo.copy) {
            return None;
        }
        let sent = tab.stream.as_ref().is_some_and(|s| s.session.turn().is_some() || !s.session.untaken().is_empty());
        let unsent = tab.pane.as_ref().is_some_and(|p| p.chat.draft().is_some() || p.chat.holds_pictures());
        Some(if sent { Some(USED) } else { unsent.then_some(UNSENT) })
    }

    pub(crate) fn undo_account_copy(&mut self, now: Instant, tab: u64) {
        let Some(at) = self.copy_undos.iter().position(|u| u.tab == tab && u.check.is_none()) else { return };
        let blocked = self.copy_tab(&self.copy_undos[at]);
        if self.copy_undos[at].until < now || blocked.is_none() {
            self.copy_undos.remove(at);
            return;
        }
        if let Some(Some(why)) = blocked {
            // Text not sent yet can still be cleared, and Undo pressed again.
            if why == USED {
                self.copy_undos.remove(at);
            }
            return self.toast(why.into(), now);
        }
        if self.source.is_demo() {
            self.copy_undos.remove(at);
            return self.close_tab_now(tab);
        }
        let Some((original, copy)) = self.copy_files(&self.copy_undos[at]) else {
            self.copy_undos.remove(at);
            return self.toast("Not undone: the original session is no longer in the list".into(), now);
        };
        match Job::start(self.wake_fn(), move |_, _| nothing_new(&original, &copy)) {
            Ok(job) => self.copy_undos[at].check = Some(job),
            Err(e) => self.error("Not undone", e.to_string()),
        }
    }

    fn copy_files(&self, undo: &CopyUndo) -> Option<(PathBuf, PathBuf)> {
        let original = &self.sessions[*self.by_id.get(&undo.original)?];
        let copy = match self.by_id.get(&undo.copy) {
            Some(&i) => self.sessions[i].file.clone(),
            None => {
                let tab = self.tabs.get(undo.tab)?;
                let account = claude_switch_core::account(&self.config, tab.account.as_deref()?).ok()?;
                let cwd = tab.cwd.as_deref().unwrap_or(&original.cwd);
                crate::view::handover_transcript(&account.cli_dir, cwd, &undo.copy)
            }
        };
        Some((original.file.clone(), copy))
    }

    /// Ends notes whose time or tab is gone, and carries on what Undo started. True to redraw.
    pub(crate) fn tick_copy_undo(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for undo in std::mem::take(&mut self.copy_undos) {
            let blocked = self.copy_tab(&undo);
            let checking = undo.check.as_ref().map(Job::running);
            let keep = match (blocked, checking) {
                (None, _) => false,
                (Some(Some(USED)), None) => false,
                (_, None) => undo.until > now,
                (_, Some(true)) => true,
                (Some(why), Some(false)) => {
                    let clean = undo.check.as_ref().and_then(Job::take) == Some(true);
                    match why {
                        None if clean => self.remove_copy(now, &undo),
                        why => self.toast(why.unwrap_or(USED).into(), now),
                    }
                    false
                }
            };
            if keep {
                self.copy_undos.push(undo);
            } else {
                changed = true;
            }
        }
        changed | self.tick_copy_removals(now)
    }

    fn remove_copy(&mut self, now: Instant, undo: &CopyUndo) {
        let Some((original, file)) = self.copy_files(undo) else { return };
        let title = self.by_id.get(&undo.original).map(|&i| self.title_of(&self.sessions[i]).to_owned());
        let account = self.tabs.get(undo.tab).and_then(|t| t.account.clone());
        self.close_tab_now(undo.tab);
        if self.tabs.get(undo.tab).is_some() {
            return;
        }
        if let (Some((key, before)), Some(account)) = (&undo.folder, account) {
            self.undo_folder_default(key, &account, before);
        }
        self.select(&undo.original);
        self.toast("Undone: the original session is unchanged".into(), now);
        self.copy_removals.push(CopyRemoval {
            original,
            copy: undo.copy.clone(),
            file,
            title: format!("{} (copy)", title.unwrap_or_default()),
            next: now + LOOK,
            until: now + ENDING,
        });
    }

    fn undo_folder_default(&mut self, key: &str, account: &str, before: &FolderDefault) {
        if self.marks.folder_default_parts(key) == Some((Some(account), App::Cli)) {
            self.set_folder_open_parts(key, before.as_ref().map(|(account, app)| (account.as_deref(), *app)));
        }
    }

    fn tick_copy_removals(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for mut removal in std::mem::take(&mut self.copy_removals) {
            if removal.next > now {
                self.copy_removals.push(removal);
                continue;
            }
            let listed = self.by_id.contains_key(&removal.copy);
            if listed && self.delete_block(&removal.copy).is_none() {
                let guard =
                    crate::delete::DeleteGuard { nothing_new_since: Some(removal.original), ..Default::default() };
                self.start_delete_guarded(now, &removal.copy, removal.title, true, None, guard);
                changed = true;
            } else if now < removal.until {
                if !listed && removal.file.is_file() {
                    self.refresh(now);
                }
                removal.next = now + LOOK;
                self.copy_removals.push(removal);
            } else if removal.file.is_file() {
                self.warn(
                    "The copy was kept",
                    format!("Claude Code did not end in time, so “{}” stays in the list.", removal.title),
                );
                changed = true;
            }
        }
        changed
    }
}

/// The notes, newest lowest, under the title bar: the message box stays free.
pub(crate) fn draw(st: &mut AppState, p: &mut Painter, window: Rect) {
    let pal = *st.pal();
    let notes: Vec<_> = st.copy_undos.iter().map(|u| (u.tab, u.text.clone(), u.check.is_some())).collect();
    for (k, (tab, text, checking)) in notes.into_iter().enumerate() {
        let most = (window.w - 32.0).max(0.0);
        let w = (p.measure(Face::Ui, 13.0, &text) + 96.0).min(most);
        let r = Rect::new(window.cx() - w / 2.0, st.main_top + 10.0 + k as f32 * 44.0, w, 38.0);
        st.animation.overlay(r);
        p.frame(r, crate::windowlook::Cards::for_frame(st, p).decoration(8.0), pal.bar, pal.line);
        p.text(Face::Ui, 13.0, r.x + 13.0, r.cy(), &text, pal.text, (w - 94.0).max(0.0));
        let button = Rect::new(r.right() - 70.0, r.y + 5.0, 64.0, 28.0);
        if checking {
            mdshared_ui::overlay::draw_dialog_button_disabled(p, &pal, button, "Undo", false);
            continue;
        }
        let target = Target::UndoCopy(tab);
        let (hover, pressed) = (st.hover == Some(target), st.pressed == Some(target));
        mdshared_ui::overlay::draw_dialog_button(p, &pal, button, "Undo", false, hover, pressed);
        st.hits.push((button, target));
    }
}
#[cfg(test)]
mod tests;
