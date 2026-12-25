//! Pointer and keyboard controls for the terminal tab strip.

use crate::text_hint::TextHint;
use std::time::Instant;

use mdshared_ui::gfx::Rect;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::menu::{Item, MarkedItem, Menu};

use crate::dialogs::{self, Dialog, NameFor, Pending};
use crate::native_chat_tab::NativeMode;
use crate::state::{AppState, MenuKind, Target};

pub(crate) const RENAME: u32 = 0;
pub(crate) const CLOSE: u32 = 1;
pub(crate) const CLOSE_OTHERS: u32 = 2;
pub(crate) const COMPACT: u32 = 3;
const COPY_BASE: u32 = 4;
/// Above every `COPY_BASE + account` id.
pub(crate) const OPEN_FOLDER: u32 = 100_000;
pub(crate) const FIND: u32 = 100_001;
const SPLIT_RIGHT: u32 = 100_002;
const SPLIT_DOWN: u32 = 100_003;
const CLOSE_PANE: u32 = 100_004;
/// The goal's entries (`view::chat::goal`): set or edit, pause or resume, clear.
pub(crate) const GOAL: u32 = 100_010;
const GOAL_END: u32 = GOAL + 8;
/// A JSON-mode tab's protocol log (`stream_tab`).
const COPY_PROTOCOL: u32 = 100_020;
/// Per-tab automatic handover point override (`tab_handover_point_menu`).
pub(crate) const HANDOVER_POINT: u32 = 100_021;
/// Open an OpenCode chat tab's session in a companion terminal tab (`opencode --session`).
const OPEN_IN_TERMINAL: u32 = 100_022;
const OPEN_IN_CHAT: u32 = 100_023;
const RETRY_OPENCODE: u32 = 100_024;
const FLIP_OPENCODE: u32 = 100_025;
pub(crate) const REVIEW_OPENCODE: u32 = 100_026;
/// Non-selectable heading row in the per-tab handover menu.
const HANDOVER_MENU_HEADING: u32 = u32::MAX;
/// Per-tab "Where it continues" override items in `tab_handover_point_menu`.
const CONTINUE_IN_USE_SETTING: u32 = 10_000;
const CONTINUE_IN_BASE: u32 = 10_001;

/// What a choice of "Where it continues" does, for its tooltip in the tab's menu.
pub(crate) fn continue_in_tip(mode: claude_switch_core::compact::ContinueIn) -> &'static str {
    use claude_switch_core::compact::ContinueIn;
    match mode {
        ContinueIn::FreshSession => {
            "The handover writer (Haiku on the session's account, or OpenCode, as set in Settings › \
             Handovers) summarises the transcript. This tab then clears and continues in a new session \
             with that note. The main model never rereads the old conversation, so this is the cheapest \
             choice once the prompt cache has expired."
        }
        ContinueIn::SameSession => {
            "Runs Claude Code's own /compact in this tab and keeps the session ID, so Chrome tab groups \
             and background jobs stay. The session's own model summarises the whole conversation, so once \
             the prompt cache has expired it reads it all again at full price. Not available in JSON tabs \
             (they use fresh session)."
        }
        ContinueIn::NewTab => {
            "The handover writer summarises the transcript and a new tab continues with it as its first \
             message. This tab stays as it is."
        }
    }
}

/// The tooltip of "This tab, same session" in a JSON tab, where it is off.
const SAME_SESSION_OFF_TIP: &str = "Off in JSON tabs: Switch runs Claude Code's own /compact only in terminal \
     tabs. A JSON tab continues in a fresh session instead.";

/// The tooltips of the "Where it continues" rows of a tab's handover menu, by item id: the
/// setting's row names what it gives in this tab (`global` is the setting).
fn continue_in_tips(global: claude_switch_core::compact::ContinueIn, is_stream: bool) -> Vec<(u32, String)> {
    use claude_switch_core::compact::ContinueIn;
    let setting = if is_stream && global == ContinueIn::SameSession {
        format!(
            "Follows Settings › Handovers (now: {}). This JSON tab uses {} instead.",
            global.label(),
            ContinueIn::FreshSession.label()
        )
    } else {
        format!("Follows Settings › Handovers (now: {}).", global.label())
    };
    let mut tips = vec![(CONTINUE_IN_USE_SETTING, setting)];
    for (i, &(mode, _, _)) in ContinueIn::OPTIONS.iter().enumerate() {
        let tip =
            if is_stream && mode == ContinueIn::SameSession { SAME_SESSION_OFF_TIP } else { continue_in_tip(mode) };
        tips.push((CONTINUE_IN_BASE + i as u32, tip.to_owned()));
    }
    tips
}

#[derive(Clone, Copy)]
pub struct Drag {
    pub id: u64,
    from: (f32, f32),
    pub started: bool,
}

fn crossed(x: f32, y: f32, r: Rect, right: bool) -> bool {
    let mid = r.x + r.w / 2.0;
    r.w > 0.0 && y >= r.y && y < r.bottom() && if right { x >= mid } else { x <= mid }
}

pub fn number(name: &KeyName, mods: Mods, terminal: bool) -> Option<usize> {
    if terminal || !mods.ctrl || mods.shift || mods.alt || mods.control {
        return None;
    }
    match name {
        KeyName::Char(c @ '1'..='9') => Some(*c as usize - '0' as usize),
        _ => None,
    }
}

impl AppState {
    pub fn begin_tab_drag(&mut self, id: u64, x: f32, y: f32) {
        self.tabs.drag = (!crate::tabs::fixed(id)).then_some(Drag { id, from: (x, y), started: false });
    }

    pub fn move_tab_drag(&mut self, x: f32, y: f32) -> bool {
        let Some(drag) = &mut self.tabs.drag else { return false };
        let began = !drag.started && (x - drag.from.0).abs().max((y - drag.from.1).abs()) >= 5.0;
        drag.started |= began;
        if !drag.started {
            return false;
        }
        let id = drag.id;
        let Some(at) = self.tabs.index(id) else { return false };
        let hit = |id| self.hits.iter().find_map(|(r, t)| (*t == Target::Tab(id)).then_some(*r));
        // Use the last painted rectangles, including when a single motion crosses several tabs.
        // After a move, old hits are discarded until the strip paints at its new positions.
        let mut to = at;
        for (j, tab) in self.tabs.list.iter().enumerate().take(at).rev() {
            if !hit(tab.id).is_some_and(|r| crossed(x, y, r, false)) {
                break;
            }
            to = j;
        }
        for (j, tab) in self.tabs.list.iter().enumerate().skip(at + 1) {
            if !hit(tab.id).is_some_and(|r| crossed(x, y, r, true)) {
                break;
            }
            to = j;
        }
        if to == at {
            return began;
        }
        let tab = self.tabs.list.remove(at);
        self.tabs.list.insert(to, tab);
        self.hits.retain(|(_, target)| !matches!(target, Target::Tab(_) | Target::TabClose(_)));
        true
    }

    pub fn tab_menu(&mut self, id: u64, anchor: Rect) {
        let Some(tab) = self.tabs.get(id) else { return };
        if tab.is_native() {
            let items = self.native_tab_menu_items(id);
            self.menu = Some((MenuKind::Tab(id), Menu::new(items, 0.0, 0.0, false).around(anchor)));
            return;
        }
        if tab.is_opencode_chat() {
            let folder = self.tab_folder(id).is_some();
            let has_session = tab.opencode_chat_session().is_some();
            let mut items = vec![
                Item::new(FLIP_OPENCODE, tab.flip_label()),
                Item::new(OPEN_IN_TERMINAL, "Open in terminal").enabled(has_session),
                Item::new(OPEN_FOLDER, "Open working folder").enabled(folder),
                Item::new(RENAME, "Rename tab…").sep(),
                Item::new(CLOSE, "Close").text_hint("session stays running"),
                Item::new(CLOSE_OTHERS, "Close others").enabled(self.tabs.list.len() > 1),
            ];
            if tab.can_review_work() {
                items.insert(0, Item::new(REVIEW_OPENCODE, "Review unfinished work…"));
            }
            self.menu = Some((MenuKind::Tab(id), Menu::new(items, 0.0, 0.0, false).around(anchor)));
            return;
        }
        let can_copy = tab.resume_id.as_ref().is_some_and(|id| self.by_id.contains_key(id));
        let mut items: Vec<_> = self
            .config
            .accounts
            .iter()
            .enumerate()
            .map(|(i, account)| {
                Item::new(COPY_BASE + i as u32, format!("Open a copy as {}", account.name)).enabled(can_copy)
            })
            .collect();
        let folder = self.tab_folder(id).is_some();
        if let Some(label) = tab.opencode_chat_action() {
            items.insert(0, Item::new(OPEN_IN_CHAT, label));
            items.insert(0, Item::new(FLIP_OPENCODE, tab.flip_label()));
        }
        if matches!(tab.opencode_lookup, Some(crate::resume_tabs::TerminalLookup::Chat)) {
            items.insert(0, Item::new(RETRY_OPENCODE, "Retry opening chat"));
        } else if matches!(tab.opencode_lookup, Some(crate::resume_tabs::TerminalLookup::Confirm)) {
            items.insert(0, Item::new(RETRY_OPENCODE, "Reopen session in OpenCode"));
        } else if matches!(tab.opencode_lookup, Some(crate::resume_tabs::TerminalLookup::Retry)) {
            items.insert(0, Item::new(RETRY_OPENCODE, "Retry session lookup"));
        }
        if tab.can_review_work() {
            items.insert(0, Item::new(REVIEW_OPENCODE, "Review unfinished work…"));
        }
        // A goal is a Claude session's: a shell or OpenCode tab has no such entries.
        let mut goal = if tab.pane.is_some() { self.goal_tab_items(id, GOAL) } else { Vec::new() };
        if let Some(first) = goal.first_mut() {
            first.separator_before = true;
        }
        items.push(Item::new(COMPACT, "Hand over as…").enabled(tab.resume_id.is_some()));
        if tab.pane.is_some() {
            let hint = match (tab.auto.point, tab.auto.continue_in) {
                (Some(p), Some(c)) => {
                    format!("{} · {}", crate::auto_handover::point_short_label(p), c.short_label())
                }
                (Some(p), None) => crate::auto_handover::point_short_label(p),
                (None, Some(c)) => c.short_label().to_owned(),
                (None, None) => "setting".to_owned(),
            };
            items.push(Item::new(HANDOVER_POINT, "Hand over at…").text_hint(hint));
        }
        items.extend([
            Item::new(OPEN_FOLDER, "Open working folder").enabled(folder),
            Item::new(FIND, "Find…").hint("Ctrl+Shift+F"),
            Item::new(SPLIT_RIGHT, "Split right").enabled(self.can_split(id)),
            Item::new(SPLIT_DOWN, "Split down").enabled(self.can_split(id)),
            Item::new(CLOSE_PANE, "Close pane").enabled(tab.shows_panes()).sep(),
        ]);
        items.extend(goal);
        if tab.stream.is_some() {
            items.push(Item::new(COPY_PROTOCOL, "Copy protocol log").sep());
        }
        items.extend([
            Item::new(RENAME, "Rename tab…").sep(),
            Item::new(CLOSE, "Close"),
            Item::new(CLOSE_OTHERS, "Close others").enabled(self.tabs.list.len() > 1),
        ]);
        self.menu = Some((MenuKind::Tab(id), Menu::new(items, 0.0, 0.0, false).around(anchor)));
    }

    pub fn tab_menu_chosen(&mut self, now: Instant, id: u64, item: u32) {
        let Some(tab) = self.tabs.get(id) else { return };
        match item {
            crate::native_chat_tab::NATIVE_HANDOVER => self.start_native_handover(id),
            crate::native_chat_tab::NATIVE_COMPACT => self.ask_native_compaction(id),
            crate::native_chat_tab::NATIVE_ALL_TOOLS => self.toggle_native_all_tools(id),
            crate::native_chat_tab::NATIVE_PLAN => self.set_native_mode(id, NativeMode::Plan),
            crate::native_chat_tab::NATIVE_ASK => self.set_native_mode(id, NativeMode::Ask),
            crate::native_chat_tab::NATIVE_EDITS => self.set_native_mode(id, NativeMode::Edits),
            crate::native_chat_tab::NATIVE_OPEN => self.set_native_mode(id, NativeMode::Open),
            crate::native_chat_tab::NATIVE_AUTO => self.set_native_mode(id, NativeMode::Sandbox),
            crate::native_chat_tab::NATIVE_NETWORK => self.toggle_native_network(id),
            crate::native_chat_tab::NATIVE_WORKTREE => self.ask_native_worktree(id),
            crate::native_chat_tab::NATIVE_MOVE_FOLDER => {
                if let Some(session) = tab.native.as_ref().map(|n| n.session.clone()) {
                    self.pick_session_folder(now, &session, None);
                }
            }
            RENAME => {
                let title = tab
                    .rename
                    .as_deref()
                    .or_else(|| {
                        tab.session
                            .as_deref()
                            .or_else(|| tab.native.as_ref().map(|n| n.session.as_str()))
                            .and_then(|id| self.marks.name(id))
                    })
                    .or_else(|| {
                        tab.opencode_chat.as_ref().and_then(|c| c.title()).map(str::trim).filter(|t| !t.is_empty())
                    })
                    .unwrap_or_else(|| {
                        if tab.term.ended.is_some() || tab.program_title.trim().is_empty() {
                            &tab.label
                        } else {
                            &tab.program_title
                        }
                    });
                self.dialog = Some(dialogs::name_dialog("Rename tab", title, NameFor::Tab(id)));
            }
            REVIEW_OPENCODE => self.review_opencode_work(id),
            FLIP_OPENCODE => self.flip_opencode(id),
            RETRY_OPENCODE => self.retry_opencode_lookup(id),
            OPEN_IN_CHAT => self.open_terminal_in_chat(id),
            OPEN_IN_TERMINAL => self.ask_open_opencode_terminal(id),
            CLOSE => self.ask_close_tab(id),
            FIND => {
                self.show_tab(id);
                self.open_find();
            }
            SPLIT_RIGHT | SPLIT_DOWN => {
                self.show_tab(id);
                let axis = if item == SPLIT_RIGHT { crate::panes::Axis::Right } else { crate::panes::Axis::Down };
                self.split_pane(now, id, axis);
            }
            CLOSE_PANE => {
                self.show_tab(id);
                self.ask_close_pane(id);
            }
            OPEN_FOLDER => {
                if let Some(folder) = self.tab_folder(id) {
                    self.open_working_folder(now, &folder);
                }
            }
            COMPACT => {
                self.ask_tab_compact(id, None);
            }
            HANDOVER_POINT => {
                let anchor = self.rect_of(Target::Tab(id)).unwrap_or(Rect::new(self.mouse.0, self.mouse.1, 0.0, 0.0));
                self.tab_handover_point_menu(id, anchor);
            }
            GOAL..=GOAL_END => self.goal_chosen(id, item - GOAL),
            COPY_PROTOCOL => {
                if self.copy_protocol_log(id) {
                    self.toast("Protocol log copied (types, ids and sizes; no content).".into(), now);
                }
            }
            CLOSE_OTHERS => {
                let running = self.tabs.list.iter().any(|tab| tab.id != id && tab.any_running());
                let (native_live, native_active_tabs) =
                    self.native_work_total(self.tabs.list.iter().filter(|t| t.id != id));
                let work = crate::tabs::OpenCodeWork::total(
                    self.tabs.list.iter().filter(|t| t.id != id && t.native.is_none()),
                );
                let native_work = crate::tabs::OpenCodeWork::total(
                    self.tabs.list.iter().filter(|t| t.id != id && t.native.is_some()),
                );
                if running || native_live.any() || work.any() || native_work.any() {
                    let mut parts = Vec::new();
                    if running {
                        parts.push("Their running programs will end.".to_owned());
                    }
                    if native_live.any() {
                        parts.push(native_live.close_others_warning(native_active_tabs));
                    }
                    if work.any() {
                        parts.push(work.close_warning());
                    }
                    if native_work.any() {
                        parts.push(native_work.native_close_warning());
                    }
                    self.dialog = Some(Dialog::Confirm {
                        title: "Close the other tabs?".into(),
                        text: parts.join(" "),
                        ok: "Close".into(),
                        then: Pending::CloseOtherTabs(id),
                    });
                } else {
                    self.close_other_tabs(id);
                }
            }
            copy => {
                if let (Some(session), Some(account)) =
                    (self.recheck_tab_identity(id), self.config.accounts.get((copy - COPY_BASE) as usize))
                {
                    self.open_copy_as(now, &session, account.slug.clone());
                }
            }
        }
    }

    /// The folder a tab works in: the one its Claude session was started in, else its session's
    /// as the list knows it. A shell tab has none.
    pub(crate) fn tab_folder(&self, id: u64) -> Option<std::path::PathBuf> {
        let tab = self.tabs.get(id)?;
        let listed = || {
            let session = tab.resume_id.as_ref().or(tab.session.as_ref())?;
            Some(self.sessions.get(*self.by_id.get(session)?)?.cwd.clone())
        };
        tab.cwd
            .clone()
            .or_else(|| tab.opencode_chat.as_ref().map(|c| c.attach().folder))
            .or_else(listed)
            .filter(|cwd| !cwd.as_os_str().is_empty())
    }

    /// A tab that runs a Claude session renames the session: its mark (list, search, the tab
    /// label, restored tabs) and, through the Chat view's gate, Claude Code's own name. A plain
    /// terminal tab, or a session the list does not know yet, only changes its label.
    pub fn rename_tab(&mut self, now: Instant, id: u64, name: &str) {
        let name = name.trim();
        let Some(tab) = self.tabs.get(id) else { return };
        if let Some(native) = tab.native.clone() {
            if self.rename_session(&native.session, name) {
                if let Some(tab) = self.tabs.get_mut(id) {
                    tab.rename = None;
                }
            } else if let Some(tab) = self.tabs.get_mut(id) {
                tab.rename = (!name.is_empty()).then(|| name.to_owned());
            }
            return;
        }
        let session = tab.pane.as_ref().and(tab.resume_id.clone().or_else(|| tab.session.clone()));
        let Some(session) = session.filter(|session| self.by_id.contains_key(session)) else {
            if let Some(tab) = self.tabs.get_mut(id) {
                tab.rename = (!name.is_empty()).then(|| name.to_owned());
            }
            return;
        };
        if !self.rename_session(&session, name) {
            return; // Not saved; the marks error was reported.
        }
        let live = !name.is_empty() && self.recheck_tab_identity(id).as_deref() == Some(session.as_str());
        let Some(tab) = self.tabs.get_mut(id) else { return };
        tab.rename = None;
        tab.cli_rename = live.then(|| crate::tabs::CliRename::new(session, name));
        tab.cli_rename_status = live.then_some("Waiting for an idle Claude Code prompt.");
        tab.cli_rename_notice_floor = None;
        if live {
            self.toast("Renamed in Switch. Claude Code gets the name when its prompt is idle.".into(), now);
        }
    }

    /// Choices offered in the per-tab "Hand over at…" menu: the same choices as Settings ›
    /// Handovers › "Hand over at", plus any custom saved global or per-tab point.
    pub(crate) fn tab_handover_point_choices(&self, id: u64) -> Vec<claude_switch_core::compact::HardPoint> {
        let override_point = self.tabs.get(id).and_then(|t| t.auto.point);
        crate::auto_handover::point_choices(std::iter::once(self.config.compact.auto_point).chain(override_point))
    }

    /// Opens the per-tab "Hand over at…" popup menu for Claude tab `id`, showing model-specific
    /// handover points and the per-tab "Where it continues" override.
    pub fn tab_handover_point_menu(&mut self, id: u64, anchor: Rect) {
        use claude_switch_core::compact::{ContinueIn, HardPoint};
        let Some(tab) = self.tabs.get(id).filter(|t| t.pane.is_some() || t.native.is_some()) else { return };
        let is_native = tab.native.is_some();
        let current = tab.auto.point;
        let current_continue = tab.auto.continue_in;
        let global = self.config.compact.auto_point;
        let global_continue = self.config.compact.continue_in();
        let chat_info = tab.pane.as_ref().map(|p| p.chat_info());
        let model =
            tab.native.as_ref().map(|n| n.model.as_str()).or_else(|| chat_info.and_then(|c| c.model.as_deref()));
        let native_context = tab
            .opencode_chat
            .as_ref()
            .filter(|_| is_native)
            .and_then(|p| p.attention_status())
            .map(|s| &s.panels.context);
        let used = if is_native {
            native_context.and_then(|c| c.tokens)
        } else {
            chat_info.and_then(|c| c.effective_context())
        };
        let context = used.unwrap_or(0);
        let limits = if is_native {
            Default::default()
        } else {
            tab.account
                .as_deref()
                .and_then(|slug| claude_switch_core::account(&self.config, slug).ok())
                .map(|a| crate::auto_handover::account_limits(&a.cli_dir, model))
                .unwrap_or_default()
        };
        let native_window = is_native.then(|| native_context.and_then(|c| c.limit));
        let window = if let Some(nw) = native_window {
            claude_switch_agent::config::effective_window(nw)
        } else {
            crate::auto_handover::model_window(model, context, &limits)
        };
        let threshold_at = |pt: HardPoint| -> u64 {
            if is_native {
                claude_switch_agent::compaction::threshold(pt, Some(window)).unwrap_or(window)
            } else {
                crate::auto_handover::point(model, context, &limits, pt).1
            }
        };
        let window_label = crate::auto_handover::tokens_label(window);
        let model_name =
            if is_native { model.map(str::to_owned) } else { model.map(crate::auto_handover::model_label) };
        let model_possessive = model_name.as_deref().map_or_else(|| "the model's".to_owned(), |m| format!("{m}'s"));
        let used_label = used.map(|n| {
            claude_switch_core::rollover::size_label(
                crate::auto_handover::tokens_label(n),
                native_context.is_some_and(|c| c.tokens_estimated),
            )
        });
        let tab_header = match (&model_name, used_label) {
            (Some(name), Some(used)) => format!("This tab: {name}, {window_label} context, {used} used"),
            (Some(name), None) => format!("This tab: {name}, {window_label} context"),
            (None, Some(used)) => format!("This tab: {window_label} context, {used} used"),
            (None, None) => format!("This tab: {window_label} context"),
        };
        let global_hint = {
            let short = crate::auto_handover::point_short_label(global);
            match global {
                HardPoint::Tokens(t) => {
                    let capped = threshold_at(global);
                    if t > capped {
                        format!("{short}, stops at {}", crate::auto_handover::tokens_label(capped))
                    } else {
                        short
                    }
                }
                _ => short,
            }
        };
        let choices = self.tab_handover_point_choices(id);
        let mut items: Vec<MarkedItem<u32>> = Vec::with_capacity(choices.len() + 10);
        items.push(Item::new(HANDOVER_MENU_HEADING, tab_header).heading());
        items.push(Item::new(0, "Use Settings › Handovers").text_hint(global_hint).checked(current.is_none()).into());
        let mut saw_tokens = false;
        let mut saw_percent = false;
        for (i, &point) in choices.iter().enumerate() {
            let item_id = i as u32 + 1;
            match point {
                HardPoint::Tokens(t) => {
                    if !saw_tokens {
                        saw_tokens = true;
                        items.push(Item::new(HANDOVER_MENU_HEADING, "A fixed number of tokens").sep().heading());
                    }
                    let at = threshold_at(point);
                    let hint = if t > at {
                        format!("stops at {}", crate::auto_handover::tokens_label(at))
                    } else {
                        let pct = (t * 100 + window / 2) / window.max(1);
                        format!("{pct}% of {window_label}")
                    };
                    items.push(
                        Item::new(item_id, format!("{} tokens", crate::auto_handover::tokens_label(t)))
                            .text_hint(hint)
                            .checked(current == Some(point))
                            .into(),
                    );
                }
                HardPoint::Percent(p) => {
                    if !saw_percent {
                        saw_percent = true;
                        items.push(
                            Item::new(HANDOVER_MENU_HEADING, format!("A share of {model_possessive} {window_label}"))
                                .sep()
                                .heading(),
                        );
                    }
                    let at = threshold_at(point);
                    items.push(
                        Item::new(item_id, format!("{p}% of {model_possessive} context"))
                            .text_hint(crate::auto_handover::tokens_label(at))
                            .checked(current == Some(point))
                            .into(),
                    );
                }
                HardPoint::Claude => {
                    let at = threshold_at(HardPoint::Claude);
                    items.push(
                        Item::new(item_id, "Just before Claude Code would compact")
                            .text_hint(crate::auto_handover::tokens_label(at))
                            .checked(current == Some(point))
                            .sep()
                            .into(),
                    );
                }
            }
        }
        let is_stream = tab.is_stream_tab();
        if !is_native {
            let effective_global = if is_stream && global_continue == ContinueIn::SameSession {
                format!("{} (JSON tab)", ContinueIn::FreshSession.label())
            } else {
                global_continue.label().to_owned()
            };
            items.push(Item::new(HANDOVER_MENU_HEADING, "Where it continues").sep().heading());
            items.push(
                Item::new(CONTINUE_IN_USE_SETTING, "Use Settings › Handovers")
                    .text_hint(effective_global)
                    .checked(current_continue.is_none())
                    .into(),
            );
            for (i, &(mode, _, label)) in ContinueIn::OPTIONS.iter().enumerate() {
                let item = if is_stream && mode == ContinueIn::SameSession {
                    Item::new(CONTINUE_IN_BASE + i as u32, label)
                        .text_hint("terminal tabs only")
                        .enabled(false)
                        .checked(false)
                } else {
                    Item::new(CONTINUE_IN_BASE + i as u32, label).checked(current_continue == Some(mode))
                };
                items.push(item.into());
            }
            let tips = continue_in_tips(global_continue, is_stream);
            self.menu_tips = Some((MenuKind::TabHandoverPoint(id), tips));
        } else {
            self.menu_tips = None;
        }
        self.menu = Some((MenuKind::TabHandoverPoint(id), Menu::new_marked(items, 0.0, 0.0, false).around(anchor)));
    }

    /// Applies a selection from the per-tab "Hand over at…" menu.
    pub fn tab_handover_point_chosen(&mut self, now: Instant, id: u64, item: u32) {
        if item == 0 {
            self.set_tab_handover_point(now, id, None);
        } else if item == CONTINUE_IN_USE_SETTING {
            self.set_tab_continue_in(now, id, None);
        } else if item >= CONTINUE_IN_BASE {
            if let Some(&(mode, _, _)) =
                claude_switch_core::compact::ContinueIn::OPTIONS.get((item - CONTINUE_IN_BASE) as usize)
            {
                self.set_tab_continue_in(now, id, Some(mode));
            }
        } else if let Some(&point) = self.tab_handover_point_choices(id).get((item - 1) as usize) {
            self.set_tab_handover_point(now, id, Some(point));
        }
    }

    /// Sets or clears (`None` = use the setting) tab `id`'s automatic handover point override.
    pub fn set_tab_handover_point(
        &mut self,
        now: Instant,
        id: u64,
        point: Option<claude_switch_core::compact::HardPoint>,
    ) {
        let Some(tab) = self.tabs.get_mut(id).filter(|t| t.pane.is_some() || t.native.is_some()) else { return };
        tab.auto.set_point(point);
        self.autosave_soon(now);
    }

    /// Sets or clears (`None` = use the setting) tab `id`'s "Where it continues" override.
    pub fn set_tab_continue_in(
        &mut self,
        now: Instant,
        id: u64,
        continue_in: Option<claude_switch_core::compact::ContinueIn>,
    ) {
        use claude_switch_core::compact::ContinueIn;
        let global = self.config.compact.continue_in();
        let Some(tab) = self.tabs.get_mut(id).filter(|t| t.pane.is_some()) else { return };
        if tab.is_stream_tab() && continue_in == Some(ContinueIn::SameSession) {
            return;
        }
        let old_effective = tab.effective_continue_in(global);
        tab.auto.set_continue_in(continue_in);
        let new_effective = tab.effective_continue_in(global);
        if old_effective != new_effective {
            self.on_tab_destination_changed(id, now);
        }
        self.autosave_soon(now);
    }

    pub fn close_other_tabs(&mut self, keep: u64) {
        if self.tabs.get(keep).is_none() {
            return;
        }
        for tab in self.tabs.list.iter().filter(|t| t.id != keep) {
            if let Err(why) = self.flush_native_history(tab.id) {
                self.error("The other tabs were not closed", why);
                return;
            }
        }
        self.show_tab(keep);
        self.tabs.list.retain(|tab| tab.id == keep);
        self.rebuild_view();
        self.publish_remote();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{source::Source, tabs::NewTab, term::Term};

    /// The tooltip the open menu shows over its row with item id `id`, the menu placed in a
    /// 900 x 1400 window (tall enough that the menu does not scroll) as drawing places it.
    fn menu_tip(app: &mut AppState, id: u32) -> Option<String> {
        let (mut gfx, mut bitmap) = (mdshared_ui::gfx::Gfx::new(), mdshared_text::Bitmap::new(900, 1400));
        let mut p = mdshared_ui::gfx::Painter::new(&mut bitmap, &mut gfx, 1.0);
        let (_, menu) = app.menu.as_mut().unwrap();
        menu.place(&mut p, 900.0, 1400.0);
        let index = menu.items.iter().position(|i| i.id == id).unwrap();
        let row = menu.row_rect(index);
        app.menu_tip_at(row.cx(), row.cy())
    }

    fn tab(app: &mut AppState, session: Option<String>) -> u64 {
        app.tabs.open(NewTab { label: "Tab".into(), color: [0; 3], session, account: None }, Term::empty((80, 24)))
    }

    #[test]
    fn a_tab_works_in_its_launch_folder_else_in_its_sessions_and_a_shell_tab_in_none() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let shell = tab(&mut app, None);
        assert_eq!(app.tab_folder(shell), None);
        let launched = tab(&mut app, None);
        app.tabs.get_mut(launched).unwrap().cwd = Some(r"C:\work\trail".into());
        assert_eq!(app.tab_folder(launched), Some(r"C:\work\trail".into()));
        let listed = app.sessions.iter().find(|s| !s.cwd.as_os_str().is_empty()).expect("demo sessions");
        let (id, cwd) = (listed.id.clone(), listed.cwd.clone());
        let resumed = tab(&mut app, Some(id));
        assert_eq!(app.tab_folder(resumed), Some(cwd));
    }

    #[test]
    fn only_an_existing_absolute_folder_is_opened() {
        assert!(crate::run::open_folder(std::path::Path::new("relative")).is_err());
        assert!(crate::run::open_folder(&std::env::current_exe().unwrap()).is_err(), "never a file");
        assert!(crate::run::open_folder(&std::env::temp_dir().join("cs-no-such-folder-81723")).is_err());
    }

    #[test]
    fn shell_failures_accumulate_in_their_own_bar_and_never_touch_another() {
        use crate::shell_open::{Failure, Queue};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let failure = |title, detail: &str| Failure { title, detail: detail.into() };
        assert!(!app.show_shell_failures(vec![]), "nothing to show leaves the window alone");
        assert!(app.shell_notice.bar().is_none());
        // A synchronous error with the same title as a shell failure: two bars, neither replaces
        // the other, and closing the shell's batch leaves it.
        app.error("Could not open the folder", "sync one".into());
        assert!(app.show_shell_failures(vec![failure("Could not open the folder", "code 5")]));
        assert!(app.show_shell_failures(vec![failure("Could not open the folder", "code 31")]));
        let shell = format!("{:?}", app.shell_notice.bar());
        assert!(shell.contains("code 5") && shell.contains("code 31"), "{shell}");
        assert!(format!("{:?}", app.info).contains("sync one") && !format!("{:?}", app.info).contains("code 5"));
        app.error("Could not open the folder", "sync two".into());
        assert!(app.shell_notice.bar().is_some(), "a new error does not clear the shell batch");
        app.shell_notice = Default::default();
        assert!(format!("{:?}", app.info).contains("sync two"), "closing the shell bar leaves the other");

        // Many failures never grow the bar past a few lines.
        let many: Vec<_> =
            (0..40).map(|n| failure("Could not open the folder", &format!("code {n} {}", "x".repeat(500)))).collect();
        app.shell_notice = Default::default();
        app.show_shell_failures(many);
        let text = format!("{:?}", app.shell_notice.bar());
        assert!(text.contains("and 37 more") && !text.contains("code 5 "), "{}", text.len());
        assert!(text.len() < 1500, "{}", text.len());
        assert!(app.shell_notice.full_text().contains("code 39 ") && text.contains("Copy"), "Copy has them all");
        app.shell_notice = Default::default();
        // An isolated queue: a report wakes the window, and the wake's drain shows it.
        let woke = std::sync::Arc::new(AtomicUsize::new(0));
        let queue = std::sync::Arc::new(Queue::default());
        let counter = woke.clone();
        queue.set_wake(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        app.shell_queue = queue.clone();
        queue.report("Could not open the folder", "code 2".into());
        assert_eq!(woke.load(Ordering::SeqCst), 1, "a report wakes the window");
        assert!(app.shell_open_failures(), "the wake's drain redraws");
        assert!(format!("{:?}", app.shell_notice.bar()).contains("code 2"));
    }

    #[test]
    fn digit_shortcuts_leave_terminal_input_and_altgr_alone() {
        let ctrl = Mods { ctrl: true, ..Default::default() };
        assert_eq!(number(&KeyName::Char('9'), ctrl, false), Some(9));
        assert_eq!(number(&KeyName::Char('0'), ctrl, false), None);
        assert_eq!(number(&KeyName::Char('2'), ctrl, true), None);
        assert_eq!(number(&KeyName::Char('2'), Mods { alt: true, ..ctrl }, false), None);
        // The terminal's Ctrl+2 (NUL): Control on macOS, where Command is the window's.
        let terminal_ctrl = if mdshared_ui::keys::MAC { Mods { control: true, ..Default::default() } } else { ctrl };
        assert_eq!(
            crate::termkeys::key(
                Some(&KeyName::Char('2')),
                terminal_ctrl,
                None,
                &Default::default(),
                false,
                crate::termkeys::Keyboard::Classic,
            ),
            crate::termkeys::KeyAction::Send(vec![0])
        );
    }

    #[test]
    fn drag_crosses_the_neighbour_midpoint_and_keeps_the_active_id() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let mut open = || {
            app.tabs
                .open(NewTab { label: "fake".into(), color: [0; 3], session: None, account: None }, Term::empty((8, 4)))
        };
        let (a, b, c) = (open(), open(), open());
        app.show_tab(a);
        app.hits.extend([
            (Rect::new(100.0, 40.0, 90.0, 40.0), Target::Tab(b)),
            (Rect::new(190.0, 40.0, 110.0, 40.0), Target::Tab(c)),
        ]);
        app.begin_tab_drag(a, 50.0, 60.0);
        assert!(app.move_tab_drag(144.0, 60.0));
        assert_eq!(app.tabs.numbered(2), Some(a));
        assert!(app.move_tab_drag(245.0, 60.0));
        assert_eq!(app.tabs.numbered(1), Some(crate::tabs::SESSIONS));
        assert_eq!(app.tabs.numbered(2), Some(b));
        assert_eq!(app.tabs.numbered(4), Some(a));
        assert_eq!(app.tabs.active, Some(a));
        app.close_other_tabs(c);
        assert_eq!(app.tabs.active, Some(c));
        assert_eq!(app.tabs.list.len(), 1);
    }

    #[test]
    fn renaming_a_claude_tab_renames_the_session_and_queues_the_cli_rename() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let session = app.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().clone();
        let tab = app.tabs.open(
            NewTab { label: "tab".into(), color: [0; 3], session: Some(session.id.clone()), account: None },
            Term::empty((8, 4)),
        );
        let pane = app.new_session_pane(crate::view::model::Source::Demo(session.file.clone()), session.cwd.clone());
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);
        let now = Instant::now();
        app.rename_tab(now, tab, "  toolkit ");
        assert_eq!(app.marks.name(&session.id), Some("toolkit"), "the list and search use the mark");
        let t = app.tabs.get(tab).unwrap();
        assert_eq!(t.rename, None, "the label follows the mark, which also survives a restart");
        assert_eq!(t.cli_rename, Some(crate::tabs::CliRename::new(session.id.clone(), "toolkit")));
        let t = app.tabs.get_mut(tab).unwrap();
        t.cli_rename = None;
        t.cli_rename_status = Some("Earlier failed rename");
        t.cli_rename_notice_floor = Some((0, 0, now + std::time::Duration::from_secs(30)));
        app.rename_tab(now, tab, "");
        assert_eq!(app.marks.name(&session.id), None, "blank goes back to the derived name");
        let t = app.tabs.get(tab).unwrap();
        assert_eq!(t.cli_rename, None, "and asks Claude Code for nothing");
        assert!(t.cli_rename_status.is_none() && t.cli_rename_notice_floor.is_none(), "no stale notice or watch");
    }

    #[test]
    fn renaming_a_plain_terminal_tab_changes_only_its_label() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let session = app.sessions[0].id.clone();
        let shell = app
            .tabs
            .open(NewTab { label: "pwsh".into(), color: [0; 3], session: None, account: None }, Term::empty((8, 4)));
        let marks = app.marks.clone();
        app.rename_tab(Instant::now(), shell, "build");
        let t = app.tabs.get(shell).unwrap();
        assert_eq!((t.rename.as_deref(), t.cli_rename.is_some()), (Some("build"), false));
        assert_eq!(app.marks.name(&session), marks.name(&session));
    }

    #[test]
    fn tab_actions_target_the_clicked_session_without_changing_list_selection() {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let selected = app.selected.clone();
        let session = app.sessions.iter().find(|s| Some(&s.id) != selected.as_ref() && s.desktop_id.is_none()).unwrap();
        let id = session.id.clone();
        let tab = app.tabs.open(
            NewTab { label: "tab".into(), color: [0; 3], session: Some(id.clone()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        let now = Instant::now();
        app.tab_menu_chosen(now, tab, COPY_BASE + 1);
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm { then: Pending::Copy { id: ref got, ref account, .. }, .. }) if got == &id && account == "work"
        ));
        app.tab_menu_chosen(now, tab, COMPACT);
        assert!(matches!(app.dialog, Some(Dialog::Compact(_))));
        app.tab_menu_chosen(now, tab, RENAME);
        dialogs::text_input(&mut app, "custom label");
        dialogs::click(&mut app, now, dialogs::OK, 0.0);
        assert_eq!(app.tabs.get(tab).unwrap().rename.as_deref(), Some("custom label"));
        assert_eq!(app.selected, selected);
    }

    #[test]
    fn tab_handover_point_menu_sets_and_clears_override() {
        use claude_switch_core::compact::HardPoint;
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let session = app.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().clone();
        let tab = app.tabs.open(
            NewTab { label: "tab".into(), color: [0; 3], session: Some(session.id.clone()), account: None },
            Term::empty((8, 4)),
        );
        let pane = app.new_session_pane(crate::view::model::Source::Demo(session.file.clone()), session.cwd.clone());
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);
        app.config.compact.auto_point = HardPoint::Tokens(250_000);
        let now = Instant::now();

        // Tab menu includes "Hand over at…" for Claude tabs and opens the choices menu.
        app.tab_menu(tab, Rect::new(0.0, 0.0, 100.0, 24.0));
        let Some((MenuKind::Tab(menu_tab), menu)) = &app.menu else { panic!("tab menu did not open") };
        assert_eq!(*menu_tab, tab);
        assert!(menu.items.iter().any(|item| item.id == HANDOVER_POINT && item.label == "Hand over at…"));

        app.tab_menu_chosen(now, tab, HANDOVER_POINT);
        let choices = app.tab_handover_point_choices(tab);
        let idx_400k = choices.iter().position(|p| *p == HardPoint::Tokens(400_000)).unwrap();
        {
            let Some((MenuKind::TabHandoverPoint(menu_tab), menu)) = &app.menu else {
                panic!("handover point menu did not open")
            };
            assert_eq!(*menu_tab, tab);
            let use_setting = menu.items.iter().find(|i| i.id == 0).unwrap();
            assert_eq!(use_setting.label, "Use Settings › Handovers");
            assert!(use_setting.checked);
            let item_400k = menu.items.iter().find(|i| i.id == idx_400k as u32 + 1).unwrap();
            assert!(!item_400k.checked);
        }

        // Choosing 400K sets the tab override and updates the Context chip tooltip.
        app.tab_handover_point_chosen(now, tab, idx_400k as u32 + 1);
        assert_eq!(app.tabs.get(tab).unwrap().auto.point, Some(HardPoint::Tokens(400_000)));
        let tip = app.session_tip(Target::Chat(crate::view::chat::Control::Context)).unwrap();
        assert!(tip.contains("400K") && tip.contains("override"), "{tip}");

        // Changing the global setting leaves the overridden tab alone.
        app.config.compact.auto_point = HardPoint::Percent(30);
        assert_eq!(app.tabs.get(tab).unwrap().auto.point, Some(HardPoint::Tokens(400_000)));
        assert_eq!(
            app.tabs.get(tab).unwrap().auto.effective_point(app.config.compact.auto_point),
            HardPoint::Tokens(400_000)
        );

        // Choosing "Use Settings › Handovers" (item 0) clears the override and reverts to the global setting.
        app.tab_handover_point_chosen(now, tab, 0);
        assert_eq!(app.tabs.get(tab).unwrap().auto.point, None);
        assert_eq!(
            app.tabs.get(tab).unwrap().auto.effective_point(app.config.compact.auto_point),
            HardPoint::Percent(30)
        );
        let tip = app.session_tip(Target::Chat(crate::view::chat::Control::Context)).unwrap();
        assert!(tip.contains("30%") && tip.contains("setting"), "{tip}");

        // Per-tab "Where it continues" override can be set and cleared from the same menu.
        app.tab_handover_point_chosen(now, tab, CONTINUE_IN_BASE + 1);
        assert_eq!(
            app.tabs.get(tab).unwrap().auto.continue_in,
            Some(claude_switch_core::compact::ContinueIn::SameSession)
        );
        app.tab_handover_point_chosen(now, tab, CONTINUE_IN_USE_SETTING);
        assert_eq!(app.tabs.get(tab).unwrap().auto.continue_in, None);
    }

    #[test]
    fn per_tab_handover_menu_labels_reflect_1m_and_200k_models_and_live_limits() {
        use claude_switch_core::Roots;
        use claude_switch_core::compact::{ContinueIn, HardPoint};
        let scratch = crate::testing::Scratch::created("cs-tab-menu-models");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.home.join(".claude")).unwrap();
        std::fs::write(roots.home.join(".claude").join("settings.json"), r#"{"autoCompactWindow":400000}"#).unwrap();
        let mut app = AppState::new(Source::Real(roots), Some(false), Default::default());
        app.config.compact.auto_point = HardPoint::Tokens(400_000);
        app.config.compact.set_continue_in(ContinueIn::SameSession);
        let tab = app.tabs.open(
            NewTab { label: "tab".into(), color: [0; 3], session: Some("s1".into()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        let mut pane =
            app.new_session_pane(crate::view::model::Source::File(scratch.join("s1.jsonl")), scratch.to_path_buf());
        pane.chat_info_mut().model = Some("claude-opus-5-5".into());
        pane.chat_info_mut().context = Some(312_000);
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);

        // 1M model (Opus 5.5, 312K used) with 400K autoCompactWindow:
        app.tab_handover_point_menu(tab, Rect::new(0.0, 0.0, 100.0, 24.0));
        let Some((MenuKind::TabHandoverPoint(_), menu)) = &app.menu else { panic!() };
        assert_eq!(menu.items[0].label, "This tab: Opus 5.5, 1M context, 312K used");
        assert!(menu.is_heading(0));
        let use_point = menu.items.iter().find(|i| i.id == 0).unwrap();
        assert_eq!((use_point.label.as_str(), use_point.hint.as_str()), ("Use Settings › Handovers", "400K"));
        assert!(menu.items.iter().any(|i| i.label == "A fixed number of tokens"));
        assert!(menu.items.iter().any(|i| i.label == "A share of Opus 5.5's 1M"));
        let t400 = menu.items.iter().find(|i| i.label == "400K tokens").unwrap();
        assert_eq!(t400.hint, "40% of 1M");
        let t1m = menu.items.iter().find(|i| i.label == "1M tokens").unwrap();
        assert_eq!(t1m.hint, "stops at 950K");
        let p40 = menu.items.iter().find(|i| i.label == "40% of Opus 5.5's context").unwrap();
        assert_eq!(p40.hint, "400K");
        let claude = menu.items.iter().find(|i| i.label == "Just before Claude Code would compact").unwrap();
        assert_eq!(claude.hint, "367K");
        let use_cont = menu.items.iter().find(|i| i.id == CONTINUE_IN_USE_SETTING).unwrap();
        assert_eq!(
            (use_cont.label.as_str(), use_cont.hint.as_str()),
            ("Use Settings › Handovers", "This tab, same session")
        );
        // Each "Where it continues" row explains itself on hover; the setting's names the choice.
        assert_eq!(
            menu_tip(&mut app, CONTINUE_IN_USE_SETTING).unwrap(),
            "Follows Settings › Handovers (now: This tab, same session)."
        );
        let fresh = menu_tip(&mut app, CONTINUE_IN_BASE).unwrap();
        assert!(fresh.contains("Haiku") && fresh.contains("OpenCode") && fresh.contains("cheapest"), "{fresh}");
        let same = menu_tip(&mut app, CONTINUE_IN_BASE + 1).unwrap();
        assert!(same.starts_with("Runs Claude Code's own /compact") && same.contains("full price"), "{same}");
        assert_eq!(menu_tip(&mut app, CONTINUE_IN_BASE + 2).as_deref(), Some(continue_in_tip(ContinueIn::NewTab)));
        assert_eq!(menu_tip(&mut app, HANDOVER_MENU_HEADING), None, "a heading has no tip");
        assert_eq!(menu_tip(&mut app, 0), None, "the handover points keep their hints only");

        // 200K model (Sonnet 4.6, 120K used, no custom window):
        std::fs::write(scratch.join("home").join(".claude").join("settings.json"), "{}").unwrap();
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            pane.chat_info_mut().model = Some("claude-sonnet-4-6".into());
            pane.chat_info_mut().context = Some(120_000);
        }
        app.tab_handover_point_menu(tab, Rect::new(0.0, 0.0, 100.0, 24.0));
        let Some((MenuKind::TabHandoverPoint(_), menu)) = &app.menu else { panic!() };
        assert_eq!(menu.items[0].label, "This tab: Sonnet 4.6, 200K context, 120K used");
        let use_point = menu.items.iter().find(|i| i.id == 0).unwrap();
        assert_eq!(use_point.hint, "400K, stops at 190K");
        let t150 = menu.items.iter().find(|i| i.label == "150K tokens").unwrap();
        assert_eq!(t150.hint, "75% of 200K");
        let t400 = menu.items.iter().find(|i| i.label == "400K tokens").unwrap();
        assert_eq!(t400.hint, "stops at 190K");
        let p40 = menu.items.iter().find(|i| i.label == "40% of Sonnet 4.6's context").unwrap();
        assert_eq!(p40.hint, "80K");
        let claude = menu.items.iter().find(|i| i.label == "Just before Claude Code would compact").unwrap();
        assert_eq!(claude.hint, "167K");
    }

    #[test]
    fn stream_tab_disables_same_session_in_menu_and_tooltips_use_effective_choice() {
        use claude_switch_core::compact::ContinueIn;
        use mdshared_ui::gfx::Rect;
        let scratch = crate::testing::Scratch::new("cs-stream-tab-menu");
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.config.compact.set_continue_in(ContinueIn::SameSession);
        let tab = app.tabs.open(
            NewTab { label: "json".into(), color: [0; 3], session: Some("s1".into()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        let pane =
            app.new_session_pane(crate::view::model::Source::File(scratch.join("s1.jsonl")), scratch.to_path_buf());
        let link: std::sync::Arc<dyn claude_switch_stream::child::Link + Sync> =
            std::sync::Arc::new(claude_switch_stream::fake::Fake::new());
        {
            let t = app.tabs.get_mut(tab).unwrap();
            t.pane = Some(pane);
            t.stream = Some(crate::stream_tab::StreamTab::new(link, None, None));
        }
        app.tabs.active = Some(tab);

        app.tab_handover_point_menu(tab, Rect::new(0.0, 0.0, 100.0, 24.0));
        let Some((MenuKind::TabHandoverPoint(_), menu)) = &app.menu else { panic!() };
        let use_cont = menu.items.iter().find(|i| i.id == CONTINUE_IN_USE_SETTING).unwrap();
        assert_eq!(use_cont.hint, "This tab, fresh session (JSON tab)");
        let same = menu.items.iter().find(|i| i.label == "This tab, same session").unwrap();
        assert!(!same.enabled, "SameSession must be disabled on stream tabs");
        assert!(!same.checked, "SameSession must not show checked on stream tabs");
        assert_eq!(same.hint, "terminal tabs only");
        // The disabled row still says why it is off, and the setting's row what this tab does.
        assert_eq!(menu_tip(&mut app, CONTINUE_IN_BASE + 1).as_deref(), Some(SAME_SESSION_OFF_TIP));
        assert_eq!(
            menu_tip(&mut app, CONTINUE_IN_USE_SETTING).unwrap(),
            "Follows Settings › Handovers (now: This tab, same session). This JSON tab uses This tab, fresh \
             session instead."
        );
        assert_eq!(menu_tip(&mut app, CONTINUE_IN_BASE).as_deref(), Some(continue_in_tip(ContinueIn::FreshSession)));

        // Trying to set SameSession on a stream tab is ignored.
        app.set_tab_continue_in(Instant::now(), tab, Some(ContinueIn::SameSession));
        assert_eq!(app.tabs.get(tab).unwrap().auto.continue_in, None);

        // Tooltip reflects the real choice (fresh session, not same session).
        let tip = app.session_tip(crate::state::Target::Chat(crate::view::chat::Control::Context)).unwrap();
        assert!(tip.contains("This tab, fresh session"), "{tip}");
        assert!(!tip.contains("same session"), "{tip}");
    }

    #[test]
    fn switching_to_same_session_drops_pending_rollover_note() {
        use claude_switch_core::compact::ContinueIn;
        let scratch = crate::testing::Scratch::new("cs-drop-note-same-session");
        let now = Instant::now();
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        app.config.compact.trigger = claude_switch_core::rollover::Mode::Agent;
        let tab = app.tabs.open(
            NewTab { label: "term".into(), color: [0; 3], session: Some("s1".into()), account: Some("main".into()) },
            Term::empty((8, 4)),
        );
        let pane =
            app.new_session_pane(crate::view::model::Source::File(scratch.join("s1.jsonl")), scratch.to_path_buf());
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);
        app.tabs.get_mut(tab).unwrap().auto.note =
            Some(crate::auto_handover::Note::Ask { session: "s1".into(), percent: 40, since: now });

        app.set_tab_continue_in(now, tab, Some(ContinueIn::SameSession));
        assert_eq!(app.tabs.get(tab).unwrap().auto.note, None, "per-tab switch drops pending Note::Ask");

        // Also test rollover_ask_tick directly when global setting is SameSession.
        app.tabs.get_mut(tab).unwrap().auto.set_continue_in(None);
        app.config.compact.set_continue_in(ContinueIn::SameSession);
        app.tabs.get_mut(tab).unwrap().auto.note =
            Some(crate::auto_handover::Note::Ask { session: "s1".into(), percent: 40, since: now });
        app.rollover_ask_tick(now, true);
        assert_eq!(app.tabs.get(tab).unwrap().auto.note, None, "rollover_ask_tick drops Note::Ask under SameSession");
    }
}
