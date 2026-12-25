//! The modal dialogs: a confirmation, the accounts, a name to type, the settings and About. Each
//! is drawn with the toolkit's dialog pieces (`overlay`) or contains a `settings::Form`; their
//! controls are recorded as [`Target::Dialog`] hits with the numbers below.

use std::time::Instant;

use claude_switch_core::App;
use claude_switch_core::share::{LinkState, ShareState};
use claude_switch_core::usage::Demand;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, Wrap, mix};
use mdshared_ui::host::Cx;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::overlay::{
    DIALOG_FOOTER, DIALOG_PAD, dialog_button_w, dialog_card, draw_dialog_button, draw_dialog_card_with,
};
use mdshared_ui::textfield::{FieldColors, FieldHit, TextField};
use mdshared_ui::theme::Palette;

use crate::session_panel::Panel;
use crate::state::{AppState, Msg, Target};
use crate::usage_ui::AccountUsage;

#[path = "newsession.rs"]
pub(crate) mod newsession;
mod settings;
mod terminal_appearance;
pub(crate) use settings::cc_updates::refresh as refresh_updates;
pub(crate) use settings::peek::{PEEK_TIP, PeekInput};
pub(crate) use settings::{
    AutoCheckError, AutoCheckRequest, CLAUDE_CODE, CcPage, CcRead, MCP_SERVERS, McpRead, NATIVE_AGENT, NativeRead,
    TERMINAL, finish_key_jobs, is_native_settings_page, merge_native_models, native_global, refresh_helper_rows,
    refresh_native_endpoint_rows, refresh_native_page, refresh_native_rows_after_save, refresh_remote_rows,
    refresh_sessions_page, settings, settings_event, settings_page, start_key_jobs, take_claude_code_jobs,
};
#[cfg(test)]
pub(crate) use settings::{
    close_settings, native_settings_key_env, native_settings_read_models, native_settings_take_job,
    native_settings_test_endpoint, native_settings_typed_models, native_settings_url, open_native_settings,
};

pub const OK: u32 = 1;
pub const CANCEL: u32 = 2;
pub(crate) const STOP_AND_SWITCH: u32 = 3;
/// "Open in home folder" when a session's folder is gone ([`Pending::FolderGone`]).
pub(crate) const HOME_FOLDER: u32 = 7;
/// "Keep separate" when an account is added ([`Pending::AddAccount`]).
pub(crate) const KEEP_SEPARATE: u32 = 8;
/// "Open as <account>" when a session's owner matches no current account ([`Pending::UnknownOwner`]).
pub(crate) const OPEN_AS_FALLBACK: u32 = 10;
/// "Open as…" when a session's owner matches no current account ([`Pending::UnknownOwner`]).
pub(crate) const OPEN_AS_OTHER: u32 = 11;
pub(crate) const CLOSE_REVIEW_TAB: u32 = 13;
pub(crate) const DISCARD_ANSWERS: u32 = 14;
pub(crate) const OPEN_OWNER: u32 = 15;
pub const FIELD: u32 = 4;
pub const ADD: u32 = 5;
/// An account's buttons: `ACCOUNT + index * 10 + one of the `ACT_` numbers.
const ACCOUNT: u32 = 100;
const APP_UPDATE: u32 = 6;
/// About's "Welcome…": the welcome screen again.
const WELCOME: u32 = 9;
/// About's width: its three footer buttons fit at their natural width with the longest label.
pub(crate) const ABOUT_W: f32 = 480.0;
/// About's height: the version, two lines of text and the footer.
pub(crate) const ABOUT_H: f32 = 200.0;
const ACT_LOGIN: u32 = 0;
const ACT_DESKTOP: u32 = 1;
const ACT_RENAME: u32 = 2;
const ACT_REMOVE: u32 = 3;
const ACT_LINK: u32 = 4;
const ACT_REFRESH_USAGE: u32 = 5;
const ACT_MASTER: u32 = 6;
const ACT_SHARE: u32 = 7;
/// Keep a further account wholly separate, or let it share again.
const ACT_SEPARATE: u32 = 8;

/// What a confirmation leads to.
#[derive(Clone, Debug)]
pub enum Pending {
    AccountCopy(Box<crate::actions::AccountCopy>),
    ReviewOpenCode {
        tab: u64,
        answers: bool,
        review: Box<crate::view::opencode::ReviewDraft>,
    },
    DiscardOpenCodeAnswers(u64),
    Open {
        id: String,
        account: String,
        app: App,
        /// True for an automatic plain Open (owner → folder default), so deferred steps
        /// re-resolve the account live before starting.
        automatic: bool,
        /// Replacement folder chosen when the session's folder was gone (`Some(Some(path))` =
        /// picked folder, `Some(None)` = home folder), discarded if this confirmation is cancelled.
        folder: Option<Option<std::path::PathBuf>>,
        approval: Option<crate::resume_tabs::ResumeApproval>,
    },
    OpenFallback {
        id: String,
        account: String,
        app: App,
        folder: Option<Option<std::path::PathBuf>>,
        owner: String,
        login: claude_switch_core::accounts::LiveUuid,
    },
    /// A session's `session-owner.accountUuid` matches no current account in Switch:
    /// offer signing the remembered/fallback account in (`OK`), opening as `fallback`
    /// (`OPEN_AS_FALLBACK`), or choosing another account (`OPEN_AS_OTHER`).
    UnknownOwner {
        id: String,
        fallback: String,
        fallback_label: String,
        sign_in_slug: String,
        app: App,
        folder: Option<Option<std::path::PathBuf>>,
        owner: String,
        login: claude_switch_core::accounts::LiveUuid,
    },
    ApproveWaitingResume {
        tab: u64,
        approval: crate::resume_tabs::ResumeApproval,
    },
    /// Open a session in JSON mode for this opening, as an account (`AppState::open_json`).
    OpenJson {
        approval: crate::resume_tabs::ResumeApproval,
    },
    /// Open a copy (a fork) of a session as an account.
    Copy {
        id: String,
        account: String,
        /// Delete the original once the copy is written (`delete`).
        delete: bool,
        /// True for an automatic Open a copy (owner → folder default), so deferred steps
        /// re-resolve the account live before starting.
        automatic: bool,
        /// Replacement folder chosen when the session's folder was gone, discarded on cancel.
        folder: Option<Option<std::path::PathBuf>>,
        approval: Option<crate::resume_tabs::ResumeApproval>,
    },
    /// Delete a session (to the Recycle Bin, or permanently when `permanent` is true after
    /// explicit confirmation). Carries the confirmed canonical path and file identity.
    Delete {
        target: crate::delete::ConfirmedDelete,
        permanent: bool,
    },
    Remove {
        slug: String,
    },
    /// Add an account named so: "Share" (OK) or "Keep separate" ([`KEEP_SEPARATE`]).
    AddAccount {
        name: String,
    },
    /// Let an account kept separate share again ("Share" in Accounts).
    ShareAgain {
        slug: String,
    },
    /// Open the account's CLI sign-in in a terminal.
    SignIn {
        slug: String,
    },
    /// Close a terminal tab whose program runs.
    CloseTab(u64),
    /// A pane of a tab: (tab, pane).
    ClosePane(u64, crate::panes::PaneId),
    /// End a bridge job's worker process tree (the worker view).
    CancelWorker(claude_switch_core::bridge::CancelTarget),
    /// This start of a native chat's subagent.
    StopAgent {
        tab: u64,
        id: String,
        started: i64,
    },
    /// Change MCP servers through `claude mcp` (Settings › Claude Code › Status).
    Mcp(settings::McpPlan),
    CloseOtherTabs(u64),
    RestoreTab,
    ChatSlash {
        tab: u64,
        session: Option<String>,
        line: String,
        from_editor: bool,
    },
    /// Clear a native tab and start a fresh conversation in it.
    NativeClear {
        tab: u64,
        session: String,
        from_editor: bool,
        snapshot: crate::native_chat_tab::composer::ClearSnapshot,
    },
    /// Close the window, with terminal tabs that run.
    Quit,
    /// Start a JSON-mode tab's Claude Code in a folder Claude Code does not trust yet
    /// (`stream_tab`, owner Q3).
    TrustFolder(u64),
    SwitchTerminal {
        tab: u64,
        turn: Option<Instant>,
    },
    Suggest {
        ids: Vec<String>,
        batch: bool,
    },
    /// Summarize sessions for search by meaning.
    MeaningIndex,
    /// Ask a question over the kept summaries.
    MeaningAsk {
        question: String,
    },
    UnarchiveAll,
    /// The one-time question about OpenCode or claude-workers; then the Settings page, if any.
    UseHelper {
        piece: crate::helpers_offer::Piece,
        yes_then: Option<&'static str>,
    },
    ManageShell {
        tab: u64,
        generation: u64,
        tool: claude_switch_core::transcript::ItemId,
    },
    /// The session's folder is gone: "Choose folder…" (OK) or "Open in home folder", then the
    /// opening it holds (`Open`, `OpenJson`, `Copy` or `Branch`).
    FolderGone(Box<Pending>),
    /// Branch tab `tab`'s conversation at `item` (`AppState::branch_at`).
    Branch {
        id: String,
        tab: u64,
        item: claude_switch_core::transcript::ItemId,
    },
    /// Move selected hidden duplicate transcripts to the Recycle Bin.
    RemoveHidden {
        records: Vec<claude_switch_core::duplicates::hidden::Record>,
    },
    /// Move the rows chosen in Housekeeping to the Recycle Bin; the page comes back after it.
    Housekeeping(crate::housekeeping::Asked),
}

impl Pending {
    /// Whether the confirming button is the primary one, which Enter chooses: yes for opening
    /// something, no for what ends or removes something (there the safe choice, Cancel, is).
    /// Not for trusting a folder: Claude Code then runs there with its hooks and settings, so a
    /// stray Enter must not say Start.
    pub fn ok_is_primary(&self) -> bool {
        matches!(
            self,
            Pending::Open { .. }
                | Pending::OpenJson { .. }
                | Pending::Copy { delete: false, .. }
                | Pending::RestoreTab
                | Pending::SignIn { .. }
                | Pending::UnknownOwner { .. }
                | Pending::SwitchTerminal { .. }
                | Pending::FolderGone(_)
        )
    }
}

#[derive(Clone, Debug)]
pub enum NameFor {
    Add,
    Rename(String),
    Tab(u64),
    /// The goal Switch keeps for the session of this tab (`view::chat::goal`).
    Goal(u64),
    DiffComment {
        tab: u64,
        comment: crate::opencode_chat::panels::DiffComment,
    },
    NativeWorktree(u64),
}

type Shares = Vec<(String, Vec<ShareState>)>;

pub enum Dialog {
    Confirm {
        title: String,
        text: String,
        ok: String,
        then: Pending,
    },
    Accounts {
        scroll: f32,
        shares: Shares,
        reading: Option<mdshared_app::job::Job<Shares>>,
    },
    Name {
        title: String,
        field: TextField,
        hit: Option<FieldHit>,
        then: NameFor,
        error: Option<String>,
    },
    NewSession(Box<newsession::NewSession>),
    FolderOpen(Box<crate::folder_defaults::Editor>),
    Archive(Box<crate::archive::ArchiveDialog>),
    ArchiveReport(crate::archive_report::Report),
    Compact(Box<crate::compact_dialog::Compact>),
    /// "Import sessions…" (`import_dialog`).
    Import(Box<crate::import_dialog::ImportDialog>),
    /// "Housekeeping…" (`housekeeping`).
    Housekeeping(Box<crate::housekeeping::Housekeeping>),
    /// "Clean up duplicates…" (`duplicates`).
    Duplicates(Box<crate::duplicates::DuplicatesDialog>),
    Session(Box<Panel>),
    Settings(Box<settings::Settings>),
    About,
    /// Claude Code's install at the start, with "Skip this time" (`cc_update`).
    CcUpdate,
    /// The welcome screen (`welcome`).
    Welcome(Box<crate::welcome::Welcome>),
}

pub fn accounts(st: &mut AppState, now: Instant) -> Dialog {
    st.request_usage(now, Demand::Automatic, None);
    // Checking an import in CLAUDE.md can mean opening a file on another drive.
    let source = st.source.clone();
    let accounts = st.config.accounts.clone();
    let read =
        move || accounts.iter().filter(|a| !a.primary).map(|a| (a.slug.clone(), source.share_status(a))).collect();
    let (shares, reading) = if st.source.is_demo() {
        (read(), None)
    } else {
        (Vec::new(), mdshared_app::job::Job::start(st.wake_fn(), move |_, _| read()).ok())
    };
    Dialog::Accounts { scroll: 0.0, shares, reading }
}

/// New session with Native selected.
pub(crate) fn new_native_dialog(st: &AppState) -> Dialog {
    Dialog::NewSession(Box::new(newsession::NewSession::for_kind(st, newsession::Kind::Native)))
}

/// New session with Codex selected.
pub(crate) fn new_codex_dialog(st: &AppState) -> Dialog {
    Dialog::NewSession(Box::new(newsession::NewSession::for_kind(st, newsession::Kind::Codex)))
}

/// What the goal dialog says before "Start goal": what Switch will do and how to stop it.
fn goal_explainer(limit: u8) -> String {
    format!(
        "After each turn Switch sends Claude a follow-up reminder until the goal is met, at most {limit} in a row (Settings › Claude tabs › Chat). Pause or clear the goal from the goal chip or the tab menu."
    )
}

pub(crate) fn name_dialog(title: &str, text: &str, then: NameFor) -> Dialog {
    let mut field = crate::fieldmouse::undoable();
    field.set_text(text);
    field.select_all();
    Dialog::Name { title: title.into(), field, hit: None, then, error: None }
}

// ---- drawing ---------------------------------------------------------------------------------

#[cfg(test)]
impl<'a> Draw<'a> {
    pub(crate) fn for_test(hits: &'a mut Vec<(Rect, Target)>, pal: Palette) -> Self {
        Draw {
            hits,
            hover: None,
            pressed: None,
            pal,
            radius: 9.0,
            shadow: 0.0,
            scout_phase: None,
            scout_rects: Vec::new(),
        }
    }
}

pub(crate) struct Draw<'a> {
    pub hits: &'a mut Vec<(Rect, Target)>,
    pub hover: Option<Target>,
    pressed: Option<Target>,
    pub pal: Palette,
    radius: f32,
    shadow: f32,
    pub(crate) scout_phase: Option<f32>,
    pub(crate) scout_rects: Vec<Rect>,
}

impl Draw<'_> {
    /// Chooses Scout's frame for a dialog surface (Quick Switcher) and records working icons so
    /// the 1.5 s timer stays active only while visible and working (L12).
    pub(crate) fn scout_frame(&mut self, working: bool, rect: Rect) -> crate::scout_icon::Frame {
        if !working {
            crate::scout_icon::Frame::Idle
        } else if let Some(phase) = self.scout_phase {
            self.scout_rects.push(rect);
            crate::scout_icon::Frame::working(phase)
        } else {
            crate::scout_icon::Frame::Reduced
        }
    }
    pub fn card(&self, p: &mut Painter, r: Rect) -> Rect {
        draw_dialog_card_with(p, &self.pal, r, self.radius, Some(self.shadow))
    }

    pub(crate) fn button(&mut self, p: &mut Painter, r: Rect, label: &str, primary: bool, id: u32) {
        let t = Some(Target::Dialog(id));
        draw_dialog_button(p, &self.pal, r, label, primary, self.hover == t, self.pressed == t);
        self.hits.push((r, Target::Dialog(id)));
    }

    /// The ink for a reason or an error on a dialog's card, readable in both themes.
    pub(crate) fn danger_ink(&self) -> Rgb {
        mdshared_ui::tokens::legible(self.pal.danger, self.pal.popup, mdshared_ui::tokens::ACCENT_CONTRAST)
    }

    /// The look of what is chosen or ticked: a quiet fill and an accent outline over the button at
    /// `r`. Solid accent is for a window's main button only. Returns the ink for its label.
    pub(crate) fn mark_chosen(&self, p: &mut Painter, r: Rect, id: u32) -> Rgb {
        let hovered = self.hover == Some(Target::Dialog(id));
        let fill = if hovered { mix(self.pal.on, self.pal.text, 0.06) } else { self.pal.on };
        p.frame(r, 5.0, fill, self.pal.accent);
        mdshared_ui::tokens::legible(self.pal.accent, fill, mdshared_ui::tokens::ACCENT_CONTRAST)
    }

    /// One of several choices, marked when it is the `chosen` one.
    pub(crate) fn choice(&mut self, p: &mut Painter, r: Rect, label: &str, chosen: bool, id: u32) {
        self.button(p, r, if chosen { "" } else { label }, false, id);
        if chosen {
            let ink = self.mark_chosen(p, r, id);
            p.text_center(Face::Semibold, 13.0, r, label, ink);
        }
    }

    /// A tick box with its label in a button's frame; quiet, and not pressable, unless `enabled`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick_row(&mut self, p: &mut Painter, r: Rect, label: &str, on: bool, enabled: bool, id: u32) {
        use mdshared_ui::check::{TICK, Tick, draw_tick};
        let mut ink = if enabled { self.pal.text } else { self.pal.muted };
        if enabled {
            self.button(p, r, "", false, id);
            if on {
                ink = self.mark_chosen(p, r, id);
            }
        }
        let tick = if enabled { Tick::new(on) } else { Tick::disabled(on) };
        draw_tick(p, &self.pal, Rect::new(r.x + 8.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
        p.text(Face::Ui, 13.0, r.x + TICK + 16.0, r.cy(), label, ink, r.w - TICK - 24.0);
    }

    /// Footer buttons from the right, the first given rightmost. Buttons that would not fit
    /// between the card's padded edges narrow toward their labels' own width (see [`fit`]).
    pub fn footer(&mut self, p: &mut Painter, footer: Rect, buttons: &[(&str, bool, u32)]) {
        self.footer_split(p, footer, buttons, &[], 0);
    }

    /// As [`Draw::footer`], with the buttons whose ids are in `disabled` drawn muted and given no
    /// hit: shown so the user sees the action exists, with the reason said elsewhere.
    pub fn footer_disabled(&mut self, p: &mut Painter, footer: Rect, buttons: &[(&str, bool, u32)], disabled: &[u32]) {
        let layout = footer_layout(p, footer, buttons, &[]);
        let y = footer.y + (DIALOG_FOOTER - 32.0) / 2.0;
        for (&(label, primary, id), (x, w)) in buttons.iter().zip(&layout.right) {
            let r = Rect::new(*x, y, *w, 32.0);
            if disabled.contains(&id) {
                p.frame(r, 6.0, self.pal.field, self.pal.line);
                p.text_center(Face::Semibold, 13.0, r, label, self.pal.muted);
            } else {
                self.button(p, r, label, primary, id);
            }
        }
    }

    /// A footer with a group on the left too: `right` from the right edge as [`Draw::footer`],
    /// `left` from the left edge in the order given. When both groups do not fit side by side,
    /// the left group folds into one “More ▾” button with the id `more`, and true is returned
    /// so the caller can offer the folded actions in a menu. Returns the rectangle of the
    /// “More” button when it was drawn.
    pub fn footer_split(
        &mut self,
        p: &mut Painter,
        footer: Rect,
        right: &[(&str, bool, u32)],
        left: &[(&str, bool, u32)],
        more: u32,
    ) -> Option<Rect> {
        let layout = footer_layout(p, footer, right, left);
        let y = footer.y + (DIALOG_FOOTER - 32.0) / 2.0;
        for (&(label, primary, id), (x, w)) in right.iter().zip(&layout.right) {
            self.button(p, Rect::new(*x, y, *w, 32.0), label, primary, id);
        }
        if let Some((x, w)) = layout.more {
            let r = Rect::new(x, y, w, 32.0);
            self.button(p, r, MORE_LABEL, false, more);
            return Some(r);
        }
        for (&(label, primary, id), (x, w)) in left.iter().zip(&layout.left) {
            self.button(p, Rect::new(*x, y, *w, 32.0), label, primary, id);
        }
        None
    }

    pub fn title(&self, p: &mut Painter, card: Rect, text: &str) {
        p.text(
            Face::Semibold,
            16.0,
            card.x + DIALOG_PAD,
            card.y + 34.0,
            text,
            self.pal.text,
            card.w - 2.0 * DIALOG_PAD,
        );
    }
}

/// The label of the button a footer's left group folds into.
pub(crate) const MORE_LABEL: &str = "More  ▾";
const BUTTON_GAP: f32 = 8.0;
/// Between a footer's left and right groups, at least.
const GROUP_GAP: f32 = 24.0;

/// Where a footer's buttons go: (x, width) for each, and the folded “More” button if any.
#[derive(Debug, Default)]
pub(crate) struct FooterLayout {
    pub right: Vec<(f32, f32)>,
    pub left: Vec<(f32, f32)>,
    pub more: Option<(f32, f32)>,
}

pub(crate) fn footer_layout(
    p: &mut Painter,
    footer: Rect,
    right: &[(&str, bool, u32)],
    left: &[(&str, bool, u32)],
) -> FooterLayout {
    let sizes = |p: &mut Painter, labels: &mut dyn Iterator<Item = &str>| -> Vec<(f32, f32)> {
        labels
            .map(|label| {
                let natural = dialog_button_w(p, label);
                (natural, (p.measure(Face::Semibold, 13.0, label) + 20.0).ceil().min(natural))
            })
            .collect()
    };
    let (start, end) = (footer.x + DIALOG_PAD, footer.right() - DIALOG_PAD);
    let right_sizes = sizes(p, &mut right.iter().map(|b| b.0));
    let mut left_sizes = sizes(p, &mut left.iter().map(|b| b.0));
    let natural = |sizes: &[(f32, f32)]| {
        sizes.iter().map(|s| s.0).sum::<f32>() + BUTTON_GAP * sizes.len().saturating_sub(1) as f32
    };
    let mut folded = false;
    if !left_sizes.is_empty() && natural(&right_sizes) + GROUP_GAP + natural(&left_sizes) > end - start {
        left_sizes = sizes(p, &mut std::iter::once(MORE_LABEL));
        folded = true;
    }
    let group = if left_sizes.is_empty() { 0.0 } else { GROUP_GAP - BUTTON_GAP };
    let all: Vec<_> = right_sizes.iter().chain(&left_sizes).copied().collect();
    let widths = fit(&all, end - start - group, BUTTON_GAP);
    let (right_w, left_w) = widths.split_at(right_sizes.len());
    let mut layout = FooterLayout::default();
    let mut x = end;
    for &w in right_w {
        layout.right.push((x - w, w));
        x -= w + BUTTON_GAP;
    }
    let mut x = start;
    for &w in left_w {
        if folded {
            layout.more = Some((x, w));
        } else {
            layout.left.push((x, w));
        }
        x += w + BUTTON_GAP;
    }
    layout
}

/// Button widths for a row `room` wide: each its natural width when they all fit, otherwise
/// all narrowed by the same share of what each can give (down to its least width).
pub(crate) fn fit(sizes: &[(f32, f32)], room: f32, gap: f32) -> Vec<f32> {
    let gaps = gap * sizes.len().saturating_sub(1) as f32;
    let natural: f32 = sizes.iter().map(|s| s.0).sum();
    let least: f32 = sizes.iter().map(|s| s.1).sum();
    let give = natural - least;
    let t = if natural + gaps <= room || give <= 0.0 { 1.0 } else { ((room - gaps - least) / give).clamp(0.0, 1.0) };
    sizes.iter().map(|&(n, l)| (l + t * (n - l)).floor()).collect()
}

pub fn draw(st: &mut AppState, cx: &mut Cx<'_, Msg>, p: &mut Painter, window: Rect, t: f32) {
    let now = cx.now();
    if draw_with(st, cx.anim(), now, p, window, t) {
        st.animation.moving_overlay(window);
    }
}

/// [`draw`] without a window, at `now`: true while Settings is in motion.
pub fn draw_with(
    st: &mut AppState,
    anim: &mut mdshared_ui::anim::Animator,
    now: std::time::Instant,
    p: &mut Painter,
    window: Rect,
    t: f32,
) -> bool {
    let (w, h) = (window.w, window.h);
    let Some(mut dialog) = st.dialog.take() else { return false };
    let look = st.appearance;
    let cards = crate::windowlook::Cards::for_frame(st, p);
    let shadow = if st.high_contrast { 0.0 } else { cards.decoration(look.shadow) };
    if let Dialog::Settings(form) = &mut dialog {
        let moving = form.draw_layer(p, st, window, t, anim);
        st.dialog = Some(dialog);
        return moving;
    }
    let pal = *st.pal();
    let review_wake =
        matches!(dialog, Dialog::Confirm { then: Pending::ReviewOpenCode { .. }, .. }).then(|| st.opencode_chat_wake());
    cards.dim(p, &pal, window, t);
    let usage = if matches!(dialog, Dialog::Accounts { .. }) && st.config.show_usage {
        let counts = st.config.accounts.iter().map(|a| st.running_for_usage(&a.slug)).collect::<Vec<_>>();
        let (usage, statuses, demo) = (&st.usage, &st.statuses, st.source.is_demo());
        st.config
            .accounts
            .iter()
            .zip(counts)
            .map(|(a, running)| {
                let status = statuses.get(&a.slug);
                AccountUsage {
                    plan: status.and_then(|s| s.plan.as_deref()),
                    reading: usage.reading(&a.slug),
                    attempt: usage.attempt(&a.slug),
                    signed_in: status.map(|s| s.cli_logged_in),
                    running,
                    refresh: !demo && usage.can_refresh(&a.slug, now),
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    if let Dialog::Session(panel) = &mut dialog {
        panel.refresh_working(st);
    }
    let scout_phase = anim.animates().then(|| st.tabs.activity.native_phase());
    let mut d = Draw {
        hits: &mut st.hits,
        hover: st.hover,
        pressed: st.pressed,
        pal,
        radius: cards.decoration(look.radius),
        shadow,
        scout_phase,
        scout_rects: Vec::new(),
    };
    match &mut dialog {
        Dialog::Confirm { title, text, ok, then } => {
            let stop = matches!(then, Pending::SwitchTerminal { turn: Some(_), .. });
            let width: f32 = if matches!(
                then,
                Pending::UnknownOwner { .. } | Pending::ReviewOpenCode { .. } | Pending::AccountCopy(_)
            ) {
                580.0
            } else if stop {
                520.0
            } else {
                460.0
            };
            let tw = width.min(w) - 2.0 * DIALOG_PAD;
            let pictures = match then {
                Pending::ReviewOpenCode { review, .. } => review.height(tw),
                _ => 0.,
            };
            let th = pictures + p.paragraph_height_wrapped(Face::Ui, 13.0, tw, text, Wrap::Words);
            let body = th.min((h - 110.0 - DIALOG_FOOTER).max(32.0));
            let card = dialog_card(width, 90.0 + body + DIALOG_FOOTER, w, h);
            let footer = d.card(p, card);
            d.title(p, card, title);
            let r = Rect::new(card.x + DIALOG_PAD, card.y + 56.0, tw, body + 4.0);
            st.confirm_scroll = st.confirm_scroll.clamp(0.0, (th - body).max(0.0));
            let clip = p.clip(r);
            if let (Pending::ReviewOpenCode { review, .. }, Some(wake)) = (&mut *then, review_wake) {
                review.draw(p, &pal, r, st.confirm_scroll, wake);
            }
            p.paragraph_wrapped(
                Face::Ui,
                13.0,
                r.x,
                r.y + pictures + 2.0 - st.confirm_scroll,
                tw,
                text,
                pal.text,
                Wrap::Words,
            );
            p.restore(clip);
            if th > body {
                p.text(Face::Ui, 11.0, r.x, r.bottom() + 14.0, "Scroll to review the full list.", pal.muted, tw);
            }
            let buttons = confirm_buttons(ok, then);
            d.footer(p, footer, &buttons);
        }
        Dialog::Name { title, field, hit, error, then } => {
            let native = matches!(then, NameFor::Goal(id) if st.native_lives.contains_key(id));
            let goal_note = matches!(then, NameFor::Goal(_)).then(|| {
                let rounds = st.config.chat.goal_nudges;
                if !native {
                    return goal_explainer(rounds);
                }
                let reviewer = st.config.native_agent.goal_reviewer.as_ref()
                    .map_or_else(|| "the tab’s model".to_owned(), |(e, m)| format!("{e} · {m}"));
                format!("Switch sends the goal and recent results to {reviewer} after each turn. Up to {rounds} rounds. Pause or clear the goal from the tab menu.")
            });
            let note = match then {
                NameFor::Goal(_) => goal_note,
                NameFor::DiffComment { comment, .. } => Some(comment.location.clone()),
                NameFor::NativeWorktree(_) => Some("From this tab’s current Git commit.".into()),
                _ => None,
            };
            let note_h = note.as_ref().map_or(0.0, |n| {
                p.paragraph_height_wrapped(Face::Ui, 12.0, 420.0 - 2.0 * DIALOG_PAD, n, Wrap::Words) + 12.0
            });
            let card = dialog_card(420.0, 120.0 + note_h + DIALOG_FOOTER, w, h);
            let footer = d.card(p, card);
            d.title(p, card, title);
            let fr = Rect::new(card.x + DIALOG_PAD, card.y + 58.0, card.w - 2.0 * DIALOG_PAD, 32.0);
            p.frame(fr, 5.0, pal.field, pal.accent);
            let inner = fr.inset(8.0);
            let colors =
                FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
            let placeholder = match then {
                NameFor::Tab(_) => "Tab name (blank resets it)",
                NameFor::Goal(_) if native => "What the agent should keep working toward (blank clears it)",
                NameFor::Goal(_) => "What Claude should keep working toward (blank clears it)",
                NameFor::DiffComment { .. } => "Comment",
                NameFor::NativeWorktree(_) => "Worktree name",
                _ => "Account name",
            };
            field.draw(p, inner, Face::Ui, 13.0, &colors, placeholder, true, true);
            *hit = crate::fieldmouse::hit(p, inner, 13.0);
            d.hits.push((fr, Target::Dialog(FIELD)));
            if let Some(e) = error {
                p.text(Face::Ui, 12.0, fr.x, fr.bottom() + 14.0, e, pal.danger, fr.w);
            }
            if let Some(note) = &note {
                p.paragraph_wrapped(Face::Ui, 12.0, fr.x, fr.bottom() + 24.0, fr.w, note, pal.muted, Wrap::Words);
            }
            let ok = match then {
                NameFor::Goal(_) => "Start goal",
                NameFor::DiffComment { .. } => "Add to draft",
                NameFor::NativeWorktree(_) => "Create worktree",
                _ => "OK",
            };
            d.footer(p, footer, &[(ok, true, OK), ("Cancel", false, CANCEL)]);
        }
        Dialog::About => {
            let card = dialog_card(ABOUT_W, ABOUT_H, w, h);
            let footer = d.card(p, card);
            d.title(p, card, "Claude Switch");
            let x = card.x + DIALOG_PAD;
            let tw = card.w - 2.0 * DIALOG_PAD;
            p.text(Face::Ui, 13.0, x, card.y + 62.0, concat!("Version ", env!("CARGO_PKG_VERSION")), pal.muted, tw);
            p.paragraph(
                Face::Ui,
                13.0,
                x,
                card.y + 78.0,
                tw,
                st.switch_update.feedback.as_deref().unwrap_or(
                    "Lists the Claude Code sessions on this computer and opens them in the CLI or the desktop app, as any of your accounts.",
                ),
                pal.text,
            );
            d.footer(
                p,
                footer,
                &[("Close", true, CANCEL), (st.switch_update.label(), false, APP_UPDATE), ("Welcome…", false, WELCOME)],
            );
        }
        Dialog::Accounts { scroll, shares, .. } => {
            draw_accounts((&st.config, &st.statuses, &usage), &mut d, p, w, h, scroll, shares)
        }
        Dialog::NewSession(picker) => picker.draw(&mut d, p, w, h),
        Dialog::FolderOpen(editor) => editor.draw(&mut d, p, window),
        Dialog::Archive(archive) => archive.draw(&mut d, p, window),
        Dialog::ArchiveReport(report) => report.draw(&mut d, p, window),
        Dialog::Compact(dialog) => dialog.draw(&mut d, p, w, h),
        Dialog::Import(dialog) => dialog.draw(&mut d, p, w, h),
        Dialog::Housekeeping(dialog) => dialog.draw(&mut d, p, w, h),
        Dialog::Duplicates(dialog) => dialog.draw(&mut d, p, w, h),
        Dialog::Session(panel) => panel.draw(&mut d, p, window),
        Dialog::Settings(_) => {}
        Dialog::Welcome(welcome) => welcome.draw((&st.config, &st.statuses), &mut d, p, w, h),
        Dialog::CcUpdate => {
            let moving = crate::cc_update::draw_dialog(&st.cc_update, &mut d, p, anim, now, (w, h));
            st.dialog = Some(dialog);
            return moving;
        }
    }
    let scout_rects = d.scout_rects;
    st.tabs.activity.surface_scouts.extend(scout_rects);
    st.dialog = Some(dialog);
    false
}

/// The footer of a confirmation, the first button rightmost. The share questions have no
/// default: none of their buttons is primary.
pub(crate) fn confirm_buttons<'a>(ok: &'a str, then: &'a Pending) -> Vec<(&'a str, bool, u32)> {
    let primary = then.ok_is_primary();
    let mut buttons = vec![(ok, primary, OK)];
    if let Pending::AccountCopy(copy) = then
        && let Some((_, label)) = &copy.owner
    {
        buttons.push((label, false, OPEN_OWNER));
    }
    if let Pending::ReviewOpenCode { answers, .. } = then {
        if *answers {
            buttons.push(("Discard answers…", false, DISCARD_ANSWERS));
        } else {
            buttons.push(("Close tab…", false, CLOSE_REVIEW_TAB));
        }
    }
    if matches!(then, Pending::SwitchTerminal { turn: Some(_), .. }) {
        buttons.push(("Stop the turn and switch", false, STOP_AND_SWITCH));
    }
    if matches!(then, Pending::FolderGone(_)) {
        buttons.push(("Open in home folder", false, HOME_FOLDER));
    }
    if matches!(then, Pending::AddAccount { .. }) {
        buttons.push(("Keep separate", false, KEEP_SEPARATE));
    }
    if let Pending::UnknownOwner { fallback_label, .. } = then {
        buttons.push((fallback_label.as_str(), false, OPEN_AS_FALLBACK));
        buttons.push(("Open as\u{2026}", false, OPEN_AS_OTHER));
    }
    let asks = matches!(then, Pending::AddAccount { .. } | Pending::ShareAgain { .. });
    buttons.push(("Cancel", !primary && !asks, CANCEL));
    buttons
}

type StView<'a> = (
    &'a claude_switch_core::Config,
    &'a std::collections::HashMap<String, claude_switch_core::AccountStatus>,
    &'a [AccountUsage<'a>],
);

const BLOCK: f32 = 96.0;
const DUPLICATE_BLOCK: f32 = 24.0;
const SHARE_BLOCK: f32 = 58.0;
/// The row about Claude Code's settings, under each account when there are several.
const SETTINGS_BLOCK: f32 = 40.0;

fn account_usage_layout(body: Rect, y: f32, h: f32) -> (Rect, Rect) {
    let left = body.x + DIALOG_PAD - 1.0 + 18.0;
    let right = body.right() - DIALOG_PAD - 7.0;
    let usage = Rect::new(left, y, (right - left).max(0.0), h);
    let width = 86.0_f32.min(usage.w);
    let refresh = Rect::new(right - width, y + 6.0, width, 28.0);
    (usage, refresh)
}

fn draw_accounts(
    (config, statuses, usage): StView<'_>,
    d: &mut Draw<'_>,
    p: &mut Painter,
    w: f32,
    h: f32,
    scroll: &mut f32,
    shares: &[(String, Vec<ShareState>)],
) {
    let pal = d.pal;
    let duplicates = claude_switch_core::accounts::duplicate_logins_from_statuses(&config.accounts, statuses);
    let dup_of = |slug: &str| duplicates.iter().find(|g| g.accounts.iter().any(|x| x.slug == slug));
    let settings_row = if config.accounts.len() > 1 { SETTINGS_BLOCK } else { 0.0 };
    let content: f32 = config
        .accounts
        .iter()
        .map(|a| {
            let dup = if dup_of(&a.slug).is_some() { DUPLICATE_BLOCK } else { 0.0 };
            (if a.primary { BLOCK } else { BLOCK + SHARE_BLOCK }) + dup + settings_row
        })
        .sum::<f32>()
        + usage.iter().map(AccountUsage::height).sum::<f32>()
        + 8.0;
    let now = claude_switch_core::usage::now_ms();
    let card = dialog_card(640.0, 60.0 + content + DIALOG_FOOTER, w, h);
    let footer = d.card(p, card);
    d.title(p, card, "Accounts");
    let body = Rect::new(card.x + 1.0, card.y + 54.0, card.w - 2.0, footer.y - card.y - 54.0);
    *scroll = scroll.clamp(0.0, (content - body.h).max(0.0));
    let old = p.clip(body);
    let x = card.x + DIALOG_PAD;
    let tw = card.w - 2.0 * DIALOG_PAD;
    let mut y = body.y - *scroll;
    // The right edge of the Refresh button: every button pair ends there too.
    let rx = x + tw - 8.0;
    for (k, a) in config.accounts.iter().enumerate() {
        let base = ACCOUNT + k as u32 * 10;
        p.rbox(Rect::new(x, y + 7.0, 10.0, 10.0), 5.0, a.color);
        let nw = p.text(Face::Semibold, 14.0, x + 18.0, y + 12.0, &a.name, pal.text, tw * 0.6);
        if a.primary {
            p.text(Face::Ui, 12.0, x + 26.0 + nw, y + 12.0, "first account", pal.muted, 160.0);
        }
        let status = statuses.get(&a.slug);
        let line = match status {
            Some(s) if s.cli_logged_in => {
                let mut parts = vec!["Signed in to the CLI".to_string()];
                parts.extend(s.display_name.clone());
                if usage.is_empty() {
                    parts.extend(s.plan.clone());
                }
                parts.extend(s.email.clone());
                parts.join(" \u{b7} ")
            }
            Some(_) => "Not signed in to the CLI".to_string(),
            None => "Not read yet".to_string(),
        };
        let desk = match status {
            Some(s) if s.desktop_used => "Desktop app used",
            Some(_) => "Desktop app not used yet",
            None => "",
        };
        p.text(Face::Ui, 12.0, x + 18.0, y + 33.0, &format!("{line}    {desk}"), pal.muted, tw - 18.0);
        let dup = dup_of(&a.slug);
        let dup_h = if let Some(group) = dup {
            p.text(Face::Ui, 12.0, x + 18.0, y + 52.0, &group.summary(), pal.warn, tw - 18.0);
            DUPLICATE_BLOCK
        } else {
            0.0
        };
        let mut bx = x + 18.0;
        let by = y + 50.0 + dup_h;
        let mut buttons =
            vec![("Sign in to CLI", ACT_LOGIN), ("Open Desktop as this account", ACT_DESKTOP), ("Rename", ACT_RENAME)];
        if !a.primary {
            buttons.push(("Remove", ACT_REMOVE));
        }
        for (label, act) in buttons {
            let primary = act == ACT_LOGIN && dup.is_some();
            let bw = (p.measure(Face::Ui, 13.0, label) + 24.0).round();
            let r = Rect::new(bx, by, bw, 28.0);
            if r.y >= body.y && r.bottom() <= body.bottom() {
                d.button(p, r, label, primary, base + act);
            } else {
                draw_dialog_button(p, &pal, r, label, primary, false, false);
            }
            bx += bw + 8.0;
        }
        y += BLOCK + dup_h;
        if let Some(u) = usage.get(k) {
            let (area, button) = account_usage_layout(body, y - 6.0, u.height());
            u.draw(p, &pal, area, button, now);
            if button.y >= body.y && button.bottom() <= body.bottom() {
                if u.refresh {
                    d.button(p, button, "Refresh", false, base + ACT_REFRESH_USAGE);
                } else {
                    mdshared_ui::overlay::draw_dialog_button_disabled(p, &pal, button, "Refresh", false);
                }
            }
            y += u.height();
        }
        let separate = config.settings_share.is_separate(&a.slug);
        // Share and Keep separate depend on the setting alone. Only Link now needs the scan.
        let states = shares.iter().find(|(s, _)| s == &a.slug).map_or(&[][..], |(_, v)| v.as_slice());
        if !a.primary && separate {
            let label = "Share";
            let bw = (p.measure(Face::Ui, 13.0, label) + 24.0).round();
            let text = if states.is_empty() {
                "Kept separate. Links have not been checked yet.".into()
            } else {
                separate_text(states)
            };
            let clip = p.clip(Rect::new(x + 18.0, y - 12.0, tw - bw - 26.0, 44.0));
            p.paragraph_wrapped(Face::Ui, 12.0, x + 18.0, y - 8.0, tw - bw - 26.0, &text, pal.text, Wrap::Words);
            p.restore(clip);
            let r = Rect::new(rx - bw, y - 6.0, bw, 28.0);
            if r.y >= body.y && r.bottom() <= body.bottom() {
                d.button(p, r, label, false, base + ACT_SEPARATE);
            }
            y += SHARE_BLOCK;
        } else if !a.primary {
            let names =
                |want: LinkState| -> Vec<&str> { states.iter().filter(|s| s.state == want).map(|s| s.name).collect() };
            let (linked, missing, conflict) =
                (names(LinkState::Linked), names(LinkState::Missing), names(LinkState::Conflict));
            let mut text = if states.is_empty() {
                "Links have not been checked yet.".to_owned()
            } else {
                format!(
                    "Shared with the first account: {}",
                    if linked.is_empty() { "nothing yet".into() } else { linked.join(", ") }
                )
            };
            if !missing.is_empty() {
                text.push_str(&format!(". Not linked yet: {}", missing.join(", ")));
            }
            let keep = "Keep separate";
            let kw = (p.measure(Face::Ui, 13.0, keep) + 24.0).round();
            let lw = if missing.is_empty() { tw - kw - 26.0 } else { tw - kw - 128.0 };
            // Two lines at most: the conflict line is below.
            let clip = p.clip(Rect::new(x + 18.0, y - 12.0, lw, 44.0));
            p.paragraph_wrapped(Face::Ui, 12.0, x + 18.0, y - 8.0, lw, &text, pal.text, Wrap::Anywhere);
            p.restore(clip);
            if !conflict.is_empty() {
                p.text(Face::Ui, 12.0, x + 18.0, y + 34.0, &conflict_text(&conflict), pal.warn, tw - 18.0);
            }
            let r = Rect::new(rx - kw, y - 6.0, kw, 28.0);
            if r.y >= body.y && r.bottom() <= body.bottom() {
                d.button(p, r, keep, false, base + ACT_SEPARATE);
            }
            if !missing.is_empty() {
                let r = Rect::new(rx - kw - 100.0, y - 6.0, 92.0, 28.0);
                if r.y >= body.y && r.bottom() <= body.bottom() {
                    d.button(p, r, "Link now", true, base + ACT_LINK);
                }
            }
            y += SHARE_BLOCK;
        }
        if config.accounts.len() > 1 {
            let share = &config.settings_share;
            let master = settings_master(config);
            let text = if separate {
                "Claude Code settings: this account's own (kept separate)."
            } else if a.slug == master {
                "Claude Code settings: the master. A change in any sharing account goes to the others."
            } else if share.shares(&a.slug) {
                "Claude Code settings: shared with the other accounts."
            } else {
                "Claude Code settings: this account's own."
            };
            let colour = if share.shares(&a.slug) || a.slug == master { pal.text } else { pal.muted };
            let mut bx = rx;
            if a.slug != master && !separate {
                for (label, act) in
                    [(if share.shares(&a.slug) { "Keep own" } else { "Share" }, ACT_SHARE), ("Make master", ACT_MASTER)]
                {
                    let bw = (p.measure(Face::Ui, 13.0, label) + 24.0).round();
                    bx -= bw;
                    let r = Rect::new(bx, y - 8.0, bw, 28.0);
                    if r.y >= body.y && r.bottom() <= body.bottom() {
                        d.button(p, r, label, false, base + act);
                    }
                    bx -= 8.0;
                }
            }
            p.text(Face::Ui, 12.0, x + 18.0, y + 6.0, text, colour, bx - x - 26.0);
            y += SETTINGS_BLOCK;
        }
        if k + 1 < config.accounts.len() {
            p.fill(Rect::new(x, y - 10.0, rx - x, p.px()), pal.line);
        }
    }
    p.restore(old);
    // The list scrolls: say so with the toolkit's overlay bar (drawn at rest, thin).
    if let Some((track, thumb)) = mdshared_ui::scroll::scrollbar(body, content, body.h, *scroll) {
        mdshared_ui::scroll::draw_scrollbar(p, &pal, track, thumb, false);
    }
    d.footer(p, footer, &[("Close", true, CANCEL), ("Add account…", false, ADD)]);
}

// ---- events ----------------------------------------------------------------------------------

impl AppState {
    /// "Set up endpoint…" keeps New session for when Settings closes. It is dropped once Settings
    /// gave way to another window. A question or a name asked from Settings can lead back there.
    pub(crate) fn drop_replaced_session(&mut self) {
        if !matches!(&self.dialog, Some(Dialog::Settings(_) | Dialog::Confirm { .. } | Dialog::Name { .. })) {
            self.session_after_settings = None;
        }
    }
}

/// A press on a dialog control.
pub fn click(st: &mut AppState, now: Instant, id: u32, x: f32) {
    clicked(st, now, id, x);
    st.drop_replaced_session();
}

fn clicked(st: &mut AppState, now: Instant, id: u32, x: f32) {
    let Some(dialog) = st.dialog.take() else { return };
    match dialog {
        Dialog::Confirm { then, title, text, ok } => match (id, then) {
            (OK, Pending::ReviewOpenCode { .. }) => {
                if mdshared_ui::platform::set_clipboard_text(&text) {
                    st.toast("Copied unfinished work.".into(), now);
                } else {
                    st.toast("Could not copy. Your unfinished work is still available.".into(), now);
                }
            }
            (CLOSE_REVIEW_TAB, Pending::ReviewOpenCode { tab, answers: false, .. }) => st.ask_close_tab(tab),
            (DISCARD_ANSWERS, Pending::ReviewOpenCode { tab, answers: true, .. }) => {
                st.ask_discard_opencode_answers(tab)
            }
            (OK, Pending::DiscardOpenCodeAnswers(tab)) => st.discard_opencode_answers(tab, &text),
            (OPEN_OWNER, Pending::AccountCopy(copy)) if copy.restoring => {
                if let Some((slug, _)) = copy.owner {
                    st.restore_as_owner(now, slug);
                }
            }
            (OK | CANCEL, Pending::AccountCopy(copy)) if copy.restoring => st.confirm_restore_tab(now, id == OK),
            (OPEN_OWNER, Pending::AccountCopy(copy)) => st.open_original_owner(now, *copy),
            (OK, then @ (Pending::Open { .. } | Pending::AccountCopy(_))) => st.run_folder_pending(now, then),
            (OK, Pending::OpenFallback { id, account, app, folder, owner, login }) => {
                st.open_fallback(now, &id, &account, app, folder, (owner, login))
            }
            (OK, Pending::UnknownOwner { sign_in_slug, .. }) => {
                sign_in(st, now, &sign_in_slug);
            }
            (OPEN_AS_FALLBACK, Pending::UnknownOwner { id, fallback, app, folder, owner, login, .. }) => {
                st.open_fallback(now, &id, &fallback, app, folder, (owner, login))
            }
            (OPEN_AS_OTHER, Pending::UnknownOwner { id, .. }) => {
                st.select(&id);
                st.command(now, crate::actions::OPEN_AS, None);
            }
            (OK, Pending::ApproveWaitingResume { tab, approval }) => st.approve_waiting_resume(now, tab, approval),
            (OK, then @ Pending::OpenJson { .. }) => st.run_folder_pending(now, then),
            (OK, then @ Pending::Copy { .. }) => st.run_folder_pending(now, then),
            (OK, Pending::Delete { target, permanent }) => st.delete_confirmed(now, target, permanent),
            (OK, Pending::RemoveHidden { records }) => st.start_remove_hidden(now, records),
            (id, Pending::Housekeeping(asked)) => st.housekeeping_answered(now, asked, id == OK),
            (OK, Pending::CloseTab(tab)) => st.close_tab_now(tab),
            (OK, Pending::ClosePane(tab, pane)) => st.close_pane_now(tab, pane),
            (OK, Pending::CancelWorker(target)) => st.cancel_worker(target),
            (OK, Pending::StopAgent { tab, id, started }) => st.stop_agent(tab, &id, started),
            (OK, Pending::Mcp(plan)) => settings::mcp_run(st, plan),
            (OK, Pending::CloseOtherTabs(tab)) => st.close_other_tabs(tab),
            (OK | CANCEL, Pending::RestoreTab) => st.confirm_restore_tab(now, id == OK),
            (OK | CANCEL, Pending::TrustFolder(tab)) => st.confirm_stream_trust(tab, id == OK),
            (OK, Pending::SwitchTerminal { tab, .. }) => st.confirm_terminal_switch(tab, None, now),
            (STOP_AND_SWITCH, Pending::SwitchTerminal { tab, turn: Some(turn) }) => {
                st.confirm_terminal_switch(tab, Some(turn), now)
            }
            (OK, Pending::ChatSlash { tab, session, line, from_editor }) => {
                st.chat_confirm_slash(now, tab, session, &line, from_editor);
            }
            (OK, Pending::NativeClear { tab, session, from_editor, snapshot }) => {
                st.confirm_native_clear(tab, &session, from_editor, &snapshot);
            }
            (OK, Pending::ManageShell { tab, generation, tool }) => st.confirm_shell_manager(tab, generation, tool),
            (OK, Pending::FolderGone(then)) => st.choose_folder_for(now, *then),
            (HOME_FOLDER, Pending::FolderGone(then)) => st.open_in_home_folder(now, *then),
            (OK, Pending::Quit) => st.quit = true,
            (OK, Pending::Suggest { ids, batch }) => st.start_naming(ids, batch),
            (OK, Pending::MeaningIndex) => st.start_meaning_index(),
            (OK, Pending::MeaningAsk { question }) => st.start_meaning_question(question),
            (OK, Pending::UnarchiveAll) => st.unarchive(now, None),
            (OK | CANCEL, Pending::UseHelper { piece, yes_then }) => st.answer_helper(piece, id == OK, yes_then),
            (OK, Pending::SignIn { slug }) => {
                sign_in(st, now, &slug);
            }
            (OK, Pending::Remove { slug }) => {
                match st.source.remove(&mut st.config, &slug) {
                    Ok(()) => accounts_changed(st, now),
                    Err(e) => st.error("Not removed", e.to_string()),
                }
                st.dialog = Some(accounts(st, now));
            }
            (CANCEL, Pending::Remove { .. }) => st.dialog = Some(accounts(st, now)),
            (OK | KEEP_SEPARATE, Pending::AddAccount { name }) => add_account(st, now, &name, id == OK),
            (CANCEL, Pending::AddAccount { .. } | Pending::ShareAgain { .. }) => st.dialog = Some(accounts(st, now)),
            (OK, Pending::ShareAgain { slug }) => {
                st.config.settings_share.set_separate(&slug, false);
                st.save_config();
                if let Some(a) = st.config.accounts.iter().find(|a| a.slug == slug).cloned()
                    && let Err(e) = st.source.share_apply(&a)
                {
                    st.error("Not every link was made", e.to_string());
                }
                if let Err(e) = st.source.settings_sync(&st.config) {
                    st.error("Not every account's settings were brought in line", e.to_string());
                }
                st.dialog = Some(accounts(st, now));
            }
            (CANCEL, Pending::Quit) => st.restore_prompt_after_cancelled_quit(now),
            (CANCEL, _) => {}
            (_, then) => st.dialog = Some(Dialog::Confirm { title, text, ok, then }),
        },
        Dialog::Name { field, hit, then, title, error } => match id {
            OK => submit_name(st, now, field, hit, then, title),
            CANCEL
                if matches!(
                    then,
                    NameFor::Tab(_) | NameFor::Goal(_) | NameFor::DiffComment { .. } | NameFor::NativeWorktree(_)
                ) => {}
            CANCEL => st.dialog = Some(accounts(st, now)),
            _ => st.dialog = Some(Dialog::Name { title, field, hit, then, error }),
        },
        Dialog::About => {
            if id != CANCEL {
                st.dialog = Some(Dialog::About);
            }
            if id == APP_UPDATE {
                st.switch_update_action(now);
            }
            if id == WELCOME {
                st.open_welcome();
            }
        }
        Dialog::Accounts { scroll, shares, reading } => match id {
            CANCEL => {}
            ADD => st.dialog = Some(name_dialog("Add an account", "", NameFor::Add)),
            _ if id >= ACCOUNT => {
                let (k, act) = (((id - ACCOUNT) / 10) as usize, (id - ACCOUNT) % 10);
                st.dialog = Some(Dialog::Accounts { scroll, shares, reading });
                account_action(st, now, k, act);
            }
            _ => st.dialog = Some(Dialog::Accounts { scroll, shares, reading }),
        },
        Dialog::NewSession(mut picker) => {
            if picker.click(st, now, id) {
                if matches!(st.dialog, Some(Dialog::Settings(_))) {
                    st.session_after_settings = Some(picker);
                } else if st.dialog.is_none() {
                    st.dialog = Some(Dialog::NewSession(picker));
                }
            }
        }
        Dialog::FolderOpen(editor) => editor.click(st, id),
        Dialog::Archive(archive) => archive.click(st, id),
        Dialog::Import(mut d) => {
            if d.click(st, id) {
                st.dialog = Some(Dialog::Import(d));
            } else {
                st.open_next_import();
            }
        }
        Dialog::Housekeeping(d) => d.pressed(st, id),
        Dialog::ArchiveReport(report) => report.click(st, id),
        Dialog::Duplicates(d) => d.click(st, now, id),
        Dialog::Session(panel) => panel.click(st, now, id, false),
        Dialog::Compact(mut compact) => {
            if compact.click(st, now, id, x) {
                st.dialog = Some(Dialog::Compact(compact));
            } else {
                st.compact_closed(compact, now);
            }
        }
        d @ Dialog::Settings(_) => st.dialog = Some(d),
        Dialog::CcUpdate => st.cc_update_click(id),
        Dialog::Welcome(mut welcome) => {
            if welcome.click(st, now, id) {
                st.dialog = Some(Dialog::Welcome(welcome));
            }
        }
    }
}

/// Opens the sign-in of an account's CLI in a terminal; false when it could not be started.
pub(crate) fn sign_in(st: &mut AppState, now: Instant, slug: &str) -> bool {
    let owned = slug.to_owned();
    let key = Some(crate::launch_profiles::LaunchKey::Login(owned.clone()));
    if st.defer_for_launch(Some(slug), key, move |st, now| {
        sign_in(st, now, &owned);
    }) {
        return true;
    }
    let name = st.account_name(slug);
    match st.source.login(&st.config, slug) {
        Ok(l) => {
            st.start(now, &l, None, Some(slug), format!("Opened the sign-in for {name} in a terminal"));
            true
        }
        Err(e) => {
            st.error("Not started", e.to_string());
            false
        }
    }
}

fn account_action(st: &mut AppState, now: Instant, k: usize, act: u32) {
    let Some(a) = st.config.accounts.get(k).cloned() else { return };
    match act {
        ACT_LOGIN => {
            sign_in(st, now, &a.slug);
        }
        ACT_DESKTOP => match st.source.open_desktop(&st.config, &a.slug) {
            Ok(l) => st.start(now, &l, None, Some(&a.slug), format!("Opened the desktop app as {}", a.name)),
            Err(e) => st.error("Not started", e.to_string()),
        },
        ACT_RENAME => st.dialog = Some(name_dialog(&format!("Rename {}", a.name), &a.name, NameFor::Rename(a.slug))),
        ACT_REMOVE => {
            st.dialog = Some(Dialog::Confirm {
                title: format!("Remove {}?", a.name),
                text: format!(
                    "The account leaves this list. Its folders and its logins stay on disk, untouched: {}",
                    a.cli_dir.parent().unwrap_or(&a.cli_dir).display()
                ),
                ok: "Remove".into(),
                then: Pending::Remove { slug: a.slug },
            })
        }
        ACT_LINK => {
            if let Err(e) = st.source.share_apply(&a) {
                st.error("Not every link was made", e.to_string());
            }
            st.dialog = Some(accounts(st, now));
        }
        ACT_MASTER | ACT_SHARE => {
            let share = &mut st.config.settings_share;
            if act == ACT_MASTER {
                share.master = a.slug.clone();
                share.off.retain(|s| *s != a.slug);
            } else if share.shares(&a.slug) {
                share.off.push(a.slug.clone());
            } else {
                share.off.retain(|s| *s != a.slug);
            }
            st.save_config();
            match st.source.settings_sync(&st.config) {
                Ok(report) if report.spread() => {
                    st.toast("Claude Code settings brought in line; the replaced files were backed up".into(), now)
                }
                Ok(_) => {}
                Err(e) => st.error("Not every account's settings were brought in line", e.to_string()),
            }
            st.dialog = Some(accounts(st, now));
        }
        ACT_SEPARATE if st.config.settings_share.is_separate(&a.slug) => {
            let first = st.config.accounts.first().map_or("the first account", |a| a.name.as_str());
            st.dialog = Some(Dialog::Confirm {
                title: format!("Share {} with {first}?", a.name),
                text: share_question(first),
                ok: "Share".into(),
                then: Pending::ShareAgain { slug: a.slug },
            });
        }
        ACT_SEPARATE => {
            st.config.settings_share.set_separate(&a.slug, true);
            st.save_config();
            st.toast(format!("{} is kept separate; links made earlier stay", a.name), now);
            st.dialog = Some(accounts(st, now));
        }
        ACT_REFRESH_USAGE => {
            st.refresh(now);
            st.request_usage(now, Demand::Refresh, Some(&a.slug));
        }
        _ => {}
    }
}

fn submit_name(st: &mut AppState, now: Instant, field: TextField, hit: Option<FieldHit>, then: NameFor, title: String) {
    let name = field.text().trim().to_string();
    let result: Result<(), String> = match &then {
        NameFor::Add if claude_switch_core::accounts::check_name(&name).is_err() => {
            claude_switch_core::accounts::check_name(&name).map_err(|e| e.to_string())
        }
        NameFor::Add => {
            // Nothing is linked or synced before the owner has answered.
            let first = st.config.accounts.first().map_or("the first account", |a| a.name.as_str());
            st.dialog = Some(Dialog::Confirm {
                title: format!("Share with {first}?"),
                text: share_question(first),
                ok: "Share".into(),
                then: Pending::AddAccount { name },
            });
            return;
        }
        NameFor::Rename(slug) => st.source.rename(&mut st.config, slug, &name).map_err(|e| e.to_string()),
        NameFor::Tab(id) => {
            st.rename_tab(now, *id, &name);
            return;
        }
        NameFor::Goal(id) => {
            st.set_goal(now, *id, &name);
            return;
        }
        NameFor::DiffComment { tab, comment } => {
            if name.is_empty() {
                return;
            }
            match st.tabs.get_mut(*tab).and_then(|t| t.opencode_chat.as_mut()) {
                Some(pane) => match pane.append_diff_comment(comment, &name) {
                    Ok(()) => {
                        st.autosave_soon(now);
                        return;
                    }
                    Err(why) => Err(why),
                },
                None => Err("The source tab has closed.".into()),
            }
        }
        NameFor::NativeWorktree(tab) => match st.start_native_worktree(*tab, &name) {
            Ok(()) => return,
            Err(why) => Err(why),
        },
    };
    match result {
        Ok(()) => {
            accounts_changed(st, now);
            st.dialog = Some(accounts(st, now));
        }
        Err(e) => st.dialog = Some(Dialog::Name { title, field, hit, then, error: Some(e) }),
    }
}

/// The Accounts line of an account kept separate: what is still linked from before is named, as
/// Switch never removes a link.
pub(crate) fn separate_text(states: &[ShareState]) -> String {
    let linked: Vec<&str> = states.iter().filter(|s| s.state == LinkState::Linked).map(|s| s.name).collect();
    let start = if linked.is_empty() {
        "Kept separate: nothing is linked to the first account and no settings are copied.".to_owned()
    } else {
        format!("Kept separate: no settings are copied. Still linked from before: {}.", linked.join(", "))
    };
    format!("{start} Switch's Claude Code update setting still applies.")
}

/// What an account's own files in the place of links mean. Its own instructions are a warning: Claude
/// Code then reads none of the first account's.
fn conflict_text(conflict: &[&str]) -> String {
    let names = conflict.join(", ");
    if conflict.iter().any(|name| claude_switch_core::share::INSTRUCTIONS.contains(name)) {
        return format!("{names}: not linked, so sessions here miss the first account's instructions.");
    }
    format!("{names} is this account's own and is left alone.")
}

/// What the question on adding an account says is shared, who wins and where backups go.
pub(crate) fn share_question(first: &str) -> String {
    let linked = claude_switch_core::share::SHARED.join(", ");
    format!(
        "Share:\n\
         - Linked from {first}, so a change shows in both:\n   {linked}\n\
         - Copied before each launch: settings.json, {} preferences and your user MCP servers.\n\
         - On the first copy, {first}'s win.\n\
         - A replaced settings.json is backed up in %APPDATA%\\claude-switch\\settings-backups.\n\n\
         Keep separate:\n\
         - Nothing is linked or copied; the account starts empty. Only Switch's Claude Code\n   \
         update setting still applies to it.\n\n\
         You can change this later in Accounts. Keys: S shares, K keeps separate.",
        claude_switch_core::settings_sync::PREFS.len()
    )
}

/// Adds the account named so, shared or kept separate, then starts its sign-in.
fn add_account(st: &mut AppState, now: Instant, name: &str, share: bool) {
    match st.source.add_account(&mut st.config, name, share) {
        Ok(a) => {
            accounts_changed(st, now);
            // A new account has no login yet: its sign-in starts at once.
            if sign_in(st, now, &a.slug) {
                return;
            }
            st.dialog = Some(accounts(st, now));
        }
        Err(e) => {
            // The typed name stays, with the reason under it.
            let Dialog::Name { title, field, hit, then, .. } = name_dialog("Add an account", name, NameFor::Add) else {
                unreachable!("name_dialog makes a Name dialog")
            };
            st.dialog = Some(Dialog::Name { title, field, hit, then, error: Some(e.to_string()) });
        }
    }
}

/// The account whose Claude Code settings win a tie: the chosen one, or the first account.
fn settings_master(config: &claude_switch_core::Config) -> &str {
    let chosen = &config.settings_share.master;
    if config.accounts.iter().any(|a| &a.slug == chosen) { chosen } else { "main" }
}

/// After an account was added, renamed or removed: save, tell the bridge, read again.
fn accounts_changed(st: &mut AppState, now: Instant) {
    st.save_config();
    st.rebuild_accounts();
    st.refresh(now);
}

/// As [`key`], for a key that may be held. The Enter that opened the colour picker, the goal
/// dialog with the paused goal in it, or a handover's window must not go on to answer it.
pub fn key_press(st: &mut AppState, now: Instant, k: &KeyName, mods: Mods, text: Option<&str>, repeat: bool) -> bool {
    let held = match &st.dialog {
        Some(Dialog::Settings(s)) if s.colour_open() => matches!(k, KeyName::Enter | KeyName::Escape),
        Some(Dialog::Name { then: NameFor::Goal(_), .. } | Dialog::NewSession(_) | Dialog::Compact(_)) => {
            matches!(k, KeyName::Enter)
        }
        _ => false,
    };
    (repeat && held) || key(st, now, k, mods, text)
}

/// A key while a dialog is open. True when it was used.
pub fn key(st: &mut AppState, now: Instant, k: &KeyName, mods: Mods, text: Option<&str>) -> bool {
    let Some(mut dialog) = st.dialog.take() else { return false };
    match &mut dialog {
        Dialog::Settings(form) => {
            let o = form.key(&st.config, k, mods, text);
            st.dialog = Some(dialog);
            settings_event(st, o);
            return true;
        }
        Dialog::Name { field, .. } => {
            if field.handle_key(k, mods, text, true).is_some() {
                st.dialog = Some(dialog);
                return true;
            }
        }
        Dialog::NewSession(picker) => {
            if let Some(id) = picker.key_action(k) {
                st.dialog = Some(dialog);
                click(st, now, id, 0.0);
                return true;
            }
            if picker.key(st, k, mods, text) {
                st.dialog = Some(dialog);
                return true;
            }
        }
        Dialog::FolderOpen(editor) => editor.key(k),
        Dialog::Archive(archive) => archive.key(st, k),
        Dialog::Duplicates(d) => {
            if d.key(k, mods) {
                st.dialog = Some(dialog);
                return true;
            }
        }
        Dialog::Import(d) => {
            if d.key(st, k, mods, text) {
                st.dialog = Some(dialog);
                return true;
            }
        }
        Dialog::Housekeeping(d) => {
            if !matches!(k, KeyName::Escape) {
                if matches!(k, KeyName::Delete) {
                    st.dialog = Some(dialog);
                    click(st, now, crate::housekeeping::REMOVE, 0.0);
                    return true;
                }
                // Its own Enter: Remove is never the default.
                if d.key(st, k, mods) {
                    st.dialog = Some(dialog);
                }
                return true;
            }
        }
        Dialog::Compact(compact) => {
            let action = compact.key(k, mods, text);
            st.dialog = Some(dialog);
            if let Some(action) = action {
                click(st, now, action, 0.0);
            }
            return true;
        }
        Dialog::Session(panel) => {
            let id = panel.key(st, k, mods, text);
            if let Some(id) = id
                && let Dialog::Session(panel) = dialog
            {
                panel.click(st, now, id, mods.ctrl);
            } else {
                st.dialog = Some(dialog);
            }
            return true;
        }
        _ => {}
    }
    st.dialog = Some(dialog);
    match k {
        KeyName::Escape => click(st, now, CANCEL, 0.0),
        // Enter chooses the button drawn as primary.
        KeyName::Enter => match &st.dialog {
            Some(Dialog::Accounts { .. }) | Some(Dialog::About) => click(st, now, CANCEL, 0.0),
            Some(
                Dialog::Archive(_)
                | Dialog::Duplicates(_)
                | Dialog::ArchiveReport(crate::archive_report::Report::Saved(_)),
            ) => click(st, now, CANCEL, 0.0),
            // The share question has no default: Enter typed after the name must not answer it.
            Some(Dialog::Confirm { then: Pending::AddAccount { .. } | Pending::ShareAgain { .. }, .. }) => {}
            Some(Dialog::Confirm { then, .. }) if !then.ok_is_primary() => click(st, now, CANCEL, 0.0),
            _ => click(st, now, OK, 0.0),
        },
        // The share questions from the keyboard: S shares, K keeps separate (review L4). Enter
        // still answers nothing.
        KeyName::Char(c) if !mods.ctrl && !mods.alt => {
            let answer = match (&st.dialog, c.to_ascii_lowercase()) {
                (Some(Dialog::Confirm { then: Pending::AddAccount { .. } | Pending::ShareAgain { .. }, .. }), 's') => {
                    Some(OK)
                }
                (Some(Dialog::Confirm { then: Pending::AddAccount { .. }, .. }), 'k') => Some(KEEP_SEPARATE),
                _ => None,
            };
            if let Some(id) = answer {
                click(st, now, id, 0.0);
            }
        }
        _ => {}
    }
    true
}

mod input;
pub use input::{text_input, wheel};

#[cfg(test)]
#[path = "dialogs/accounts_tests.rs"]
mod accounts_tests;
