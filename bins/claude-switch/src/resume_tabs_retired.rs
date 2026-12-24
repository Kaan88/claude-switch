//! Saved OpenCode tabs of earlier versions. Switch no longer opens such tabs, so they never join
//! the offer to reopen: one notice names them and shows what was typed in them and not sent. The
//! rows stay in the saved tabs as they were until the user answers, so neither a crash nor going
//! back to an earlier version loses them. OpenCode's own sessions are not touched.

use std::time::Instant;

use claude_switch_core::sessions::folder_name;

use super::{Entry, OpenCodeChatRow, Restore, RestoreTabs, autosave};
use crate::dialogs::{Dialog, Pending};
use crate::opencode_chat::types::{DraftText, PromptText, Unsent};
use crate::state::AppState;

impl Entry {
    pub(super) fn retired(&self) -> bool {
        self.opencode && self.native.is_none()
    }

    fn chats(&self) -> impl Iterator<Item = &OpenCodeChatRow> {
        self.opencode_chat.iter().chain(&self.parked_chat)
    }

    /// What was typed and not known to be sent: each text, and whether it was already on its way.
    fn unsent_texts(&self) -> Vec<(&PromptText, bool)> {
        self.chats()
            .flat_map(|chat| {
                let draft = chat.draft.as_ref().map(|d| (&d.prompt, false));
                draft.into_iter().chain(chat.unsent.iter().map(|u| (&u.text, true)))
            })
            .filter(|(text, _)| !text.is_empty())
            .collect()
    }

    /// The same texts as drafts of a native tab: the first in its message box, the others beside
    /// it. Under new ids and never sent by themselves.
    fn native_drafts(&self) -> (Option<DraftText>, Vec<Unsent>) {
        let mut texts = self.unsent_texts().into_iter().map(|(text, _)| text.clone());
        let first = texts.next().map(|prompt| DraftText { prompt, shown: Vec::new() });
        (first, texts.map(Unsent::draft).collect())
    }
}

impl Restore {
    /// Takes the OpenCode rows out of `rows`, each tab once.
    pub(super) fn retire(&mut self, rows: Vec<Entry>) -> Vec<Entry> {
        let (old, rows): (Vec<_>, Vec<_>) = rows.into_iter().partition(Entry::retired);
        self.retired = autosave::union(std::mem::take(&mut self.retired), old);
        rows
    }
}

fn drafts(rows: &[Entry]) -> bool {
    rows.iter().any(|row| !row.unsent_texts().is_empty())
}

impl AppState {
    /// Shows the notice once in a run, after an automatic reopen and with nothing over the window.
    /// True when it opened.
    pub(crate) fn tell_retired_tabs(&mut self) -> bool {
        let reopens = !self.restore.pending.is_empty()
            && (self.win_file.restore_tabs == RestoreTabs::Always || self.restore.after_update);
        if self.restore.retired.is_empty()
            || self.restore.retired_told
            || self.restore.started
            || reopens
            || !self.scanned
            || self.quit
            || !self.nothing_over()
            || self.picture_overlay()
        {
            return false;
        }
        self.restore.retired_told = true;
        self.show_retired_tabs();
        true
    }

    fn show_retired_tabs(&mut self) {
        let rows = &self.restore.retired;
        let mut text = String::from("Switch no longer has OpenCode tabs. These were open last time:\n");
        for row in rows {
            let session = row.chats().find_map(|c| c.session.as_deref()).or(row.opencode_companion.as_deref());
            let kind = if row.opencode_chat.is_some() { "chat" } else { "terminal" };
            text.push_str(&format!("\n•  {} ({kind}), {}", folder_name(&row.cwd), row.cwd.display()));
            if row.panes.is_some() {
                text.push_str(", with split panes");
            }
            if session.is_some_and(|id| self.by_id.contains_key(id)) {
                text.push_str(". Its converted copy is in the session list");
            }
        }
        text.push_str(
            "\n\nTheir conversations are still in OpenCode, unchanged. To go on with one, run opencode in its folder.",
        );
        let drafts = drafts(rows);
        if drafts {
            text.push_str("\n\nText you had not sent, kept by Switch:");
            for row in rows {
                for (draft, uncertain) in row.unsent_texts() {
                    let note = if uncertain { ", may already have been sent" } else { "" };
                    text.push_str(&format!("\n\n{}{note}:\n{}", folder_name(&row.cwd), draft.full));
                    match draft.pictures.len() {
                        0 => {}
                        1 => text.push_str("\n[1 picture]"),
                        n => text.push_str(&format!("\n[{n} pictures]")),
                    }
                    if draft.unavailable {
                        text.push_str("\n[Pictures that could not be read]");
                    }
                }
            }
        }
        self.confirm_scroll = 0.0;
        self.dialog = Some(Dialog::Confirm {
            title: "OpenCode tabs were removed".into(),
            text,
            ok: if drafts { "Open the text in native agent tabs" } else { "OK" }.into(),
            then: Pending::RetiredTabs { drafts },
        });
    }

    /// The notice's text on the clipboard. It stays open: copying answers nothing.
    pub(crate) fn copy_retired_tabs(&mut self, text: &str, now: Instant) {
        let copied = mdshared_ui::platform::set_clipboard_text(text);
        self.show_retired_tabs();
        self.toast(if copied { "Copied." } else { "Could not copy. The text is kept." }.into(), now);
    }

    /// The notice is answered for good: the rows leave the saved tabs.
    pub(crate) fn forget_retired_tabs(&mut self, now: Instant) {
        let rows = std::mem::take(&mut self.restore.retired);
        self.answered_retired(&rows, now);
    }

    /// Opens a native tab for each row with unsent text, holding it. A row whose tab could not
    /// open stays saved and in the notice.
    pub(crate) fn open_retired_drafts(&mut self, now: Instant) {
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for row in std::mem::take(&mut self.restore.retired) {
            let (draft, unsent) = row.native_drafts();
            if draft.is_none() {
                done.push(row);
                continue;
            }
            match self.open_native_agent_tab_exact(&row.cwd, None, None, draft, unsent, false, false) {
                Ok(_) => done.push(row),
                Err(why) => {
                    failed.push(format!("{}: {why}", folder_name(&row.cwd)));
                    self.restore.retired.push(row);
                }
            }
        }
        self.answered_retired(&done, now);
        if !failed.is_empty() {
            self.show_retired_tabs();
            self.error("Some text was not opened and is still kept", failed.join(" "));
        }
    }

    fn answered_retired(&mut self, rows: &[Entry], now: Instant) {
        if self.autosave.unread {
            self.restore.answered_unread.extend(rows.iter().map(Entry::answer_key));
        }
        self.autosave_soon(now);
    }
}

#[cfg(test)]
#[path = "resume_tabs_retired_tests.rs"]
mod tests;
