//! A native tab's permission mode: one per tab, in its menu and its saved row, and inherited by its
//! subagents (they share its rules), its worktree tabs and its forks.

use std::time::Instant;

use mdshared_ui::menu::Item;

use super::{NATIVE_ASK, NATIVE_EDITS, NATIVE_NOTE_OPEN_1, NATIVE_NOTE_OPEN_2, NATIVE_OPEN};
use crate::state::AppState;

/// Any `match` on it is meant to be whole: a mode in which a model reviews commands comes later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeMode {
    /// Every change, command and request asks first, unless a saved rule covers it.
    Ask,
    /// Ask, with Write and Edit unasked inside the tab's folder (decision E3).
    Edits,
    /// Everything runs unasked, without a sandbox; file tools still ask for `.env` files and
    /// private folders.
    Open,
    /// Auto mode (decision E11): commands run unasked in the sandbox.
    Sandbox,
}

impl NativeMode {
    /// What a new tab starts in, and one saved before there were modes.
    pub const NEW_TAB: NativeMode = NativeMode::Open;

    /// The name in the tab's saved row.
    pub fn name(self) -> &'static str {
        match self {
            NativeMode::Ask => "ask",
            NativeMode::Edits => "edits",
            NativeMode::Open => "open",
            NativeMode::Sandbox => "sandbox",
        }
    }

    /// A name this Switch does not know, as a newer one may write, asks.
    pub fn from_name(name: &str) -> NativeMode {
        match name {
            "edits" => NativeMode::Edits,
            "open" => NativeMode::Open,
            "sandbox" => NativeMode::Sandbox,
            _ => NativeMode::Ask,
        }
    }

    /// The mode in another folder: what was allowed for one folder only does not go along.
    pub fn in_another_folder(self) -> NativeMode {
        match self {
            NativeMode::Edits | NativeMode::Sandbox => NativeMode::Ask,
            NativeMode::Ask | NativeMode::Open => self,
        }
    }
}

pub(crate) const OPEN_NOTICE_TITLE: &str = "Native agent tabs now run without asking";
pub(crate) const OPEN_NOTICE: &str = "Your native tabs switched to the new Open mode. Commands, file changes, web \
requests and MCP tools run at once, in any folder and without a sandbox. That includes deletes and force pushes. \
Only file tools still ask, for .env files and credential folders. To be asked again, open a tab's ⋯ menu and pick Ask.";

impl AppState {
    /// Moves a native tab to `mode`: the running turn and its subagents follow at once, and cards
    /// the mode allows settle themselves. Sandbox comes on once its check on a worker is through.
    pub(crate) fn set_native_mode(&mut self, id: u64, mode: NativeMode) {
        let Some(now) = self.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.mode) else { return };
        if mode == NativeMode::Sandbox {
            if now != mode {
                self.check_native_sandbox(id);
            }
            return;
        }
        if self.native_page.auto_check.as_ref().is_some_and(|(req, _)| req.tab_id == Some(id)) {
            self.native_page.auto_check_generation = self.native_page.auto_check_generation.wrapping_add(1);
            self.native_page.auto_check = None;
        }
        self.put_native_mode(id, mode);
    }

    /// Sets the mode as it is, a sandbox's check being done.
    pub(crate) fn put_native_mode(&mut self, id: u64, mode: NativeMode) {
        let Some(native) = self.tabs.get_mut(id).and_then(|t| t.native.as_mut()) else { return };
        if native.mode == mode {
            return;
        }
        native.mode = mode;
        native.network = false;
        self.sync_native_rules();
        self.autosave_soon(Instant::now());
    }

    /// Says once that saved tabs went over to Open, when no other message is up.
    pub(crate) fn say_open_mode(&mut self) {
        if self.native_open_notice && self.info.is_none() {
            self.native_open_notice = false;
            self.note(OPEN_NOTICE_TITLE, OPEN_NOTICE.into());
        }
    }
}

/// The modes' rows in a tab's menu; Sandbox's own follow them.
pub(super) fn rows(mode: Option<NativeMode>) -> Vec<Item<u32>> {
    let row = |id, label: &str, of| Item::new(id, label).enabled(mode.is_some()).checked(mode == Some(of));
    let mut items = vec![
        row(NATIVE_ASK, "Ask: changes and commands ask first", NativeMode::Ask).sep(),
        row(NATIVE_EDITS, "Edits: file edits in this folder run without asking", NativeMode::Edits),
        row(NATIVE_OPEN, "Open: everything runs without asking", NativeMode::Open),
    ];
    if mode == Some(NativeMode::Open) {
        items.extend([
            Item::new(NATIVE_NOTE_OPEN_1, "Deletes and force pushes too, without a sandbox.").enabled(false),
            Item::new(NATIVE_NOTE_OPEN_2, "File tools still ask for .env files and credential folders.").enabled(false),
        ]);
    }
    items
}
