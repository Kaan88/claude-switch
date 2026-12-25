//! The pane of an OpenCode chat (docs/OPENCODE-CHAT.md): the conversation through `view::ui` and
//! `Model::in_memory`, outgoing messages under the conversation, the cards for what OpenCode asks,
//! and the message box with model/agent pickers.

#[cfg(test)]
mod actions_shots;
#[cfg(test)]
mod actions_tests;
mod activity;
mod asks;
pub(crate) mod btw;
mod child_box;
mod composer;
mod panel;
mod plan;
#[cfg(test)]
pub(crate) use panel::PanelState;
mod revert;
mod slash;
#[cfg(test)]
mod tests;
mod workers;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mdshared_ui::anim::Animator;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::menu::Menu;
use mdshared_ui::termview::Scheme;
#[cfg(test)]
use mdshared_ui::textfield::Preedit;
use mdshared_ui::textfield::{EditLabels, FieldArea, FieldColors, FieldHit, FieldInput, FieldOutcome};
use mdshared_ui::theme::Palette;
use mdshared_ui::tooltip::{Over, Tooltip};

use crate::fieldmouse::with_gfx;
use crate::opencode_chat::types::{
    Attach, Command, DraftText, LinkState, Outgoing, Port, PromptText, REVERT_CHANGED, RevertInfo, RunState, SendState,
    Status, Unsent, Update,
};
use crate::opencode_chat_tab::{ChatPane, Drained, DrawCtx, HostAction, InputOutcome};
use crate::termfind::{Bar as FindBar, FindControl};
use crate::view::look;
use crate::view::model::Model;
use crate::view::ui::{self, Reading, Ui};
use crate::view::working::Footer;

use self::asks::AskEvent;
pub(crate) use self::asks::Asks;
pub(crate) use self::composer::ReviewDraft;
use self::composer::{Composer, ComposerAction};
pub use self::composer::{NativeComposerPrefs, NativeMode};
use self::panel::{PanelEvent, SidePanel};
use self::revert::{RevertAction, RevertCard};

/// Conversation context menu ID for staging a revert at the right-clicked user prompt.
const MENU_UNDO: u32 = 100;
/// The first entry of the list of running agents and workers (`OpenCodePane::work_choices`).
const MENU_WORK: u32 = 1000;
const MENU_FORK: u32 = 101;

/// Height of the quiet one-line `Status.notice` strip under the composer box.
const NOTICE_LINE_H: f32 = 20.0;
/// Height of an outgoing message bubble, matching Claude's Chat (`QUEUED_BUBBLE`).
const OUTGOING_BUBBLE_H: f32 = 34.0;
/// Max characters shown in an outgoing message bubble's single-line preview.
const OUTGOING_BUBBLE_CHARS: usize = 160;
/// Height of an outgoing action button pill ("Send again" / "Take back").
const OUTGOING_BTN_H: f32 = 22.0;
/// Height reserved for the empty-chat welcome header above the composer.
const WELCOME_H: f32 = 112.0;
/// Minimum conversation height before shrinking the outgoing band.
const MIN_CONV_FOR_OUTGOING: f32 = 80.0;
const SEND_NOW_LABEL: &str = "Stop and send now";
const SEND_NOW_TIP: &str = "Cuts off the current step, as Stop does, and starts the next turn with the waiting \
                            messages. Only while the agent is working.";
const NATIVE_STOP_TIP: &str =
    "Stops this turn, its foreground command, subagents and workflows, then sends the queued messages.";
const MOVE_TIP: &str = "Run the command or subagent in the background and read queued messages at the next step.";
const MOVE_WAIT: &str = "This step cannot move to the background. Your message waits until it finishes.";
const SEND_NOW_NOTE: &str = "Stopping the step to send it now…";
/// A message left waiting by Stop: OpenCode does not send it by itself, and nor does Switch.
const HELD_LABEL: &str = "Send now";
const HELD_TIP: &str = "Starts a new turn with the waiting messages, in order. Otherwise they go in, first, with your \
                        next message.";
const HELD_NOTE: &str = "Not sent: stopped before it went in. Your next message sends it first.";
const NATIVE_HELD_NOTE: &str = "Waiting for you to choose Send now.";
/// One that a staged undo holds up: Redo sends it, and Send now makes the undo final.
const NATIVE_REDO_NOTE: &str = "Goes in after Redo, or when you choose Send now.";
const NATIVE_HELD_TIP: &str = "Start a new turn with this message.";
/// A held message that needs no Send now.
const NATIVE_SWITCH_NOTE: &str = "Goes in once the model has changed.";
const HELD_SENDING_NOTE: &str = "Sending it now…";
/// Widest a wrapped tooltip gets.
const TIP_W: f32 = 320.0;

/// What `OpenCodePane` asks its host (tab/window) to perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneEvent {
    Checkpoint,
    ChoosePictures,
    NativeAction(u32),
    NativeModelPickerOpened,
    ReviewWork,
    NewSession,
    OpenTerminal,
    Copy(String),
    Cut(String),
    OpenLink(String),
    /// Show a worker job in Details.
    WorkerJob(String, Option<PathBuf>),
    Work(crate::opencode_chat::panels::WorkAction),
    DiffComment(crate::opencode_chat::panels::DiffComment),
    Fork {
        prompt: String,
        draft: DraftText,
    },
    OpenModeMenu([i32; 4]),
    PickMode(NativeMode),
    AcceptPlan {
        revision: u64,
        mode: NativeMode,
    },
    Handover,
    Clear {
        from_editor: bool,
    },
    OpenGoal {
        text: Option<String>,
        from_editor: bool,
    },
    TogglePinCommand(String),
    Redraw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OutgoingHit {
    Previous,
    Next,
    Resend(String),
    TakeBack(String),
    DiscardDraft(String),
    /// Leave the running command or subagent in the background.
    MoveForeground(String),
    /// "Stop and send now" on a queued message.
    SendNow(String),
}

const STRIP_H: f32 = 32.0;

struct OutgoingRowLayout {
    first_line: String,
    strip_label: Option<&'static str>,
    bubble_text: String,
    note: String,
    warn: bool,
    buttons: Vec<OutButton>,
    stacked: bool,
    note_h: f32,
    total_h: f32,
}

/// One button under an outgoing message, decided when the row is measured.
#[derive(Clone, Debug)]
struct OutButton {
    hit: OutgoingHit,
    label: &'static str,
    w: f32,
    /// A disabled button is drawn faint and takes no click or keyboard focus.
    enabled: bool,
    tip: Option<&'static str>,
}

impl OutButton {
    fn new(hit: OutgoingHit, label: &'static str, w: f32) -> Self {
        Self { hit, label, w, enabled: true, tip: None }
    }
}

/// What every row's Send now shares in one frame: whether it can go at all, and why not.
struct SendNowGate {
    native: bool,
    ready: bool,
    /// Why it waits whatever the row: a question to answer, or a Take back to settle.
    wait: Option<&'static str>,
    /// A message on its way starts the turn itself (a held row's Send now waits for it).
    on_its_way: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WelcomeStart {
    Command(String),
    Paste,
}

#[derive(Clone, Copy, Debug, Default)]
struct PaneLayout {
    conv: Rect,
    outgoing: Rect,
    asks: Rect,
    revert: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImeSurface {
    Overlay,
    Composer,
    Find,
    Asks,
    Child,
    Plan,
    PlanFeedback,
    PickerFilter,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StagedOpKind {
    Send { record: Unsent, cleanup: composer::DraftCleanup },
    Handover { record: Unsent, separate: bool },
    SendCommitRevert { record: Unsent, expected: RevertInfo, from_composer: bool },
    Slash { record: Unsent, name: String, text: String, cleanup: composer::DraftCleanup },
    Compact { record: Unsent, cleanup: composer::DraftCleanup },
    TakeBack(Unsent),
}

impl StagedOpKind {
    fn draft_cleanup(&self) -> composer::DraftCleanup {
        match self {
            Self::TakeBack(_) => composer::DraftCleanup::Keep,
            Self::Handover { separate, .. } => {
                if *separate {
                    composer::DraftCleanup::Keep
                } else {
                    composer::DraftCleanup::FullDraft
                }
            }
            Self::SendCommitRevert { from_composer, .. } => {
                if *from_composer {
                    composer::DraftCleanup::FullDraft
                } else {
                    composer::DraftCleanup::Keep
                }
            }
            Self::Send { cleanup, .. } | Self::Slash { cleanup, .. } | Self::Compact { cleanup, .. } => *cleanup,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StagedOp {
    /// Where the message goes, fixed when it was sent.
    destination: Option<Box<crate::opencode_chat::types::SendTarget>>,
    checkpoint_gen: Option<u64>,
    /// The user pressed Stop after it: it is kept, and not sent once it is saved.
    stopped: bool,
    kind: StagedOpKind,
}

impl StagedOp {
    fn unsent(&self) -> &Unsent {
        match &self.kind {
            StagedOpKind::TakeBack(u) => u,
            StagedOpKind::Send { record, .. }
            | StagedOpKind::Handover { record, .. }
            | StagedOpKind::SendCommitRevert { record, .. }
            | StagedOpKind::Slash { record, .. }
            | StagedOpKind::Compact { record, .. } => record,
        }
    }
}

struct Submitted {
    operation: u64,
    record: Unsent,
}

/// One entry of the list of running agents and workers.
#[derive(Clone, PartialEq)]
enum RunningWork {
    Child(String),
    Worker(String),
}

pub struct OpenCodePane {
    port: Box<dyn Port>,
    /// The pane of a native agent tab (`set_native`).
    native: bool,
    idle_notice: Option<&'static str>,
    folder: PathBuf,
    model: Model,
    ui: Ui,
    status: Status,
    message_ids: std::sync::Arc<std::collections::BTreeMap<u64, String>>,
    // Items can already belong to the child when Status switches the view.
    // Anchor the rows on screen against the map that produced them.
    painted_ids: std::sync::Arc<std::collections::BTreeMap<u64, String>>,
    /// Session ID generated before the first send on a new tab; persisted in `Attach.planned_session`
    /// until the core confirms a real `status.session`.
    planned_session: Option<String>,
    /// Staged Send / TakeBack operations persisted in `attach()` waiting for the host's checkpoint
    /// write to finish before dispatching over the port.
    pending_ops: Vec<StagedOp>,
    next_operation: u64,
    /// Sends accepted by `Port::send` awaiting an explicit operation acknowledgement from the core.
    staged_sends: Vec<Submitted>,
    /// Take Back requests accepted by `Port::send` awaiting an explicit operation acknowledgement.
    staged_take_backs: Vec<Submitted>,
    /// Saved messages dispatched via `Command::Adopt` awaiting an explicit operation acknowledgement.
    adopting_unsent: Vec<Submitted>,
    /// Saved messages whose `Command::Adopt` was refused by a full/closed port; retried on drain.
    unadopted_unsent: Vec<Unsent>,
    /// True while inside `ChatPane::{key, pointer_release}` so Send/TakeBack stage for host checkpointing.
    defer_checkpoint: bool,
    composer: Composer,
    child_box: child_box::ChildBox,
    /// The subagent whose message box gets the keyboard once its conversation is here.
    message_child: Option<String>,
    /// The conversation and the open boxes `sync_boxes` last looked at.
    boxes_at: Option<(u64, u64, u64, bool)>,
    /// The masks and the job states the boxes' texts were made from.
    worker_texts: (usize, std::collections::HashMap<String, std::sync::Arc<claude_switch_core::bridge::Job>>),
    plan: plan::Card,
    handover: Option<(Unsent, bool)>,
    browse_on_ready: bool,
    asks: Asks,
    panel: SidePanel,
    revert: RevertCard,
    layout: PaneLayout,
    outgoing_focus: Option<OutgoingHit>,
    outgoing_delta: f32,
    outgoing_first: usize,
    outgoing_last_start: usize,
    outgoing_hits: Vec<(Rect, OutgoingHit)>,
    /// Drawn outgoing buttons that are shown but cannot be used now.
    outgoing_disabled: Vec<(Rect, OutgoingHit)>,
    /// Drawn outgoing buttons with a tooltip, enabled or not, and the tip. The tooltip names one
    /// by its place in this list.
    outgoing_tips: Vec<(Rect, &'static str)>,
    tip: Tooltip<usize>,
    outgoing_hover: Option<OutgoingHit>,
    outgoing_pressed: Option<OutgoingHit>,
    welcome_starts: Vec<(String, WelcomeStart)>,
    welcome_hits: Vec<(Rect, usize)>,
    welcome_hover: Option<usize>,
    welcome_pressed: Option<usize>,
    conv_menu: Option<Menu<u32>>,
    conv_fork_prompt: Option<String>,
    /// What the entries of `conv_menu` open while it lists the running agents and workers.
    work_choices: Vec<RunningWork>,
    /// The count that opened that list.
    work_from: Rect,
    find_input: FieldInput,
    side_question: btw::SideQuestion,
    find_hits: Vec<(Rect, FindControl)>,
    find_hover: Option<FindControl>,
    find_pressed: Option<FindControl>,
    find_field_rect: Rect,
    anim: Animator,
    anim_deadline: Option<Instant>,
    blink: Option<Duration>,
    turn_started: Option<Instant>,
    working_deadline: Option<Instant>,
    /// The working row's "what runs now", kept between frames.
    working_detail: activity::Detail,
    /// The live state of the worker jobs this chat started, from the bridge's files.
    workers: workers::WorkerWatch,
    terminal_colours: Option<Scheme>,
    diff_colours: Option<look::Diff>,
    high_contrast: bool,
    scale: f32,
    mouse: (f32, f32),
    window_focused: bool,
    usage_open: bool,
    root_position: Option<ui::ChatPosition>,
    focus_before_press: bool,
    earlier_pending: bool,
    ime_surface: ImeSurface,
    ime_cancel_needed: bool,
}

pub(crate) struct PaneUiState {
    composer: Composer,
    child_box: child_box::ChildBox,
    plan: plan::Card,
    pub(crate) anchor: Option<crate::view::ChatAnchor>,
    reading_offset: Option<f32>,
    find: Option<crate::view::ui::ConvFind>,
    panel: panel::PanelState,
    side_question: btw::SideQuestion,
}

/// What a draft outside the box is called.
fn draft_label(id: &str) -> &'static str {
    if id.starts_with(crate::opencode_chat::types::UNDONE_ID) { "Undone message" } else { "Unsent draft" }
}

fn shows_compaction(status: &Status) -> bool {
    status.compaction.is_active() || (status.native_writing && !status.native_handover_writing)
}

impl OpenCodePane {
    pub(crate) fn arm_handover_as(&mut self, id: String) {
        self.handover = Some((Unsent::new(id, self.composer.prompt()), false));
    }

    #[cfg(test)]
    pub fn new(port: Box<dyn Port>, folder: PathBuf, draft: String) -> Self {
        Self::with_attach(port, Attach { folder, ..Attach::default() }, draft.into())
    }

    /// Constructs the pane seeded from `attach` so immediate saves or quits after restore keep the
    /// session, planned session, project, and unsent prompts even before the first hub status arrives.
    pub fn with_attach(port: Box<dyn Port>, attach: Attach, draft: DraftText) -> Self {
        let mut ui = Ui::default();
        ui.set_chat(true);
        ui.set_memory_rewind(true);
        // Nothing counts as seen before the first status says the history is in.
        ui.set_unread_ready(false);
        let planned_session =
            if attach.session.is_some() { None } else { attach.planned_session.filter(|s| !s.is_empty()) };
        let seeded_outgoing: Vec<Outgoing> = attach
            .unsent
            .into_iter()
            .filter(|u| !u.id.is_empty() && !u.text.is_empty())
            .map(|u| Outgoing {
                id: u.id,
                text: u.text,
                state: if u.cancelling { SendState::Cancelling } else { SendState::Uncertain },
            })
            .collect();
        let status = Status {
            session_sync_pending: attach.session.is_some(),
            session: attach.session,
            project: attach.project,
            outgoing: seeded_outgoing,
            ..Status::default()
        };
        let mut pane = Self {
            native: false,
            idle_notice: None,
            port,
            folder: attach.folder,
            model: Model::in_memory(),
            ui,
            status,
            message_ids: Default::default(),
            painted_ids: Default::default(),
            planned_session,
            pending_ops: Vec::new(),
            next_operation: 1,
            staged_sends: Vec::new(),
            staged_take_backs: Vec::new(),
            adopting_unsent: Vec::new(),
            unadopted_unsent: Vec::new(),
            defer_checkpoint: false,
            composer: Composer::new(draft),
            child_box: Default::default(),
            message_child: None,
            boxes_at: None,
            worker_texts: Default::default(),
            plan: Default::default(),
            handover: None,
            browse_on_ready: false,
            asks: Asks::default(),
            panel: SidePanel::default(),
            revert: RevertCard::default(),
            layout: PaneLayout::default(),
            outgoing_focus: None,
            outgoing_delta: 0.0,
            outgoing_first: 0,
            outgoing_last_start: 0,
            outgoing_hits: Vec::new(),
            outgoing_disabled: Vec::new(),
            outgoing_tips: Vec::new(),
            tip: Tooltip::new(),
            outgoing_hover: None,
            outgoing_pressed: None,
            welcome_starts: Vec::new(),
            welcome_hits: Vec::new(),
            welcome_hover: None,
            welcome_pressed: None,
            conv_menu: None,
            conv_fork_prompt: None,
            work_choices: Vec::new(),
            work_from: Rect::default(),
            find_input: FieldInput::new().labels(EditLabels::ENGLISH).undo_rows(true),
            side_question: btw::SideQuestion::default(),
            find_hits: Vec::new(),
            find_hover: None,
            find_pressed: None,
            find_field_rect: Rect::default(),
            anim: Animator::new(),
            anim_deadline: None,
            blink: Some(Duration::from_millis(530)),
            turn_started: None,
            working_deadline: None,
            working_detail: activity::Detail::default(),
            workers: workers::WorkerWatch::default(),
            terminal_colours: None,
            diff_colours: None,
            high_contrast: false,
            scale: 1.0,
            mouse: (-1.0, -1.0),
            window_focused: true,
            usage_open: false,
            root_position: None,
            focus_before_press: false,
            earlier_pending: false,
            ime_surface: ImeSurface::Composer,
            ime_cancel_needed: false,
        };
        pane.drain();
        pane
    }

    /// Makes this the pane of a native agent tab (`native_chat`): its welcome and box speak of
    /// the agent, and the controls only OpenCode has (agents, slash commands, compaction,
    /// pictures, the OpenCode terminal, undo) are not shown.
    pub(crate) fn set_native(&mut self) {
        self.native = true;
        self.composer.native = true;
        self.asks.native = true;
        self.panel.native = true;
        self.revert.native = true;
        self.panel.enable_diff_comments();
        self.ui.allow_shift_copy = true;
        // Construction drains the first status before the tab selects native mode.
        // Preserve restored Task links even when no further event arrives.
        self.model.native_children = Some(self.status.panels.children.clone());
        self.panel.sync_shells(&mut self.model, &self.status.panels);
    }

    pub(crate) fn set_picture_wake(&mut self, wake: crate::opencode_chat_tab::Wake) {
        self.model.picture_wake = Some(wake.clone());
        self.workers.wake = Some(wake.clone());
        self.composer.wake = Some(wake);
    }

    pub(crate) fn enable_files(&mut self, private: Vec<PathBuf>) {
        self.composer.enable_files(self.folder.clone(), private);
        if self.native
            && let Some(wake) = self.model.picture_wake.clone()
        {
            self.model.link_files(self.folder.clone(), wake);
        }
    }

    /// Drains updates from the port into the in-memory model and status.
    /// Safe to call for hidden tabs without ever calling [`draw`](Self::draw).
    pub fn drain(&mut self) -> bool {
        if !self.unadopted_unsent.is_empty() {
            let batch = std::mem::take(&mut self.unadopted_unsent);
            self.unadopted_unsent = self.submit_adoptions(batch);
        }
        let mut changed = self.composer.collect_pictures()
            | self.composer.collect_files()
            | self.model.collect()
            | self.side_question.collect();
        self.side_question.apply_usage(&mut self.status.panels.context);
        if self.workers.collect(Instant::now()) && self.workers.fill(&mut self.status.panels.workers) {
            self.mask_workers();
            self.panel.observe_order(&self.status.panels);
            self.refresh_work_list();
            changed = true;
        }
        if self.composer.limit_notice() == Some(crate::native_chat::CHANGE_AFTER_HANDOVER)
            && self.port.change_refused().is_none()
        {
            self.composer.drop_notice(crate::native_chat::CHANGE_AFTER_HANDOVER);
            changed = true;
        }
        self.tell_submissions();
        let updates = self.port.drain_with_switch_blocked(&|| {
            self.switching_blocked()
                || self.attach().unsent.iter().any(|u| {
                    !self
                        .status
                        .outgoing
                        .iter()
                        .any(|o| o.id == u.id && matches!(o.state, SendState::Held | SendState::Draft))
                        && !self.port.native_is_held(&u.id)
                })
        });
        if updates.is_empty() {
            return changed;
        }
        let had_preedit = self.has_preedit();
        for update in updates {
            match update {
                Update::Items { reset, upsert, remove, message_ids } => {
                    self.message_ids = message_ids;
                    if reset {
                        self.ui.motion = Default::default();
                        // The entries may be numbered afresh: what was seen cannot be told apart.
                        self.ui.forget_unread();
                        self.model.set_items(upsert);
                        self.earlier_pending = false;
                    } else {
                        for (id, item) in upsert {
                            self.model.upsert_item(id, item);
                        }
                        for id in remove {
                            self.model.remove_item(id);
                        }
                        if self.earlier_pending {
                            self.earlier_pending = false;
                            self.model.earlier_version = self.model.earlier_version.wrapping_add(1);
                        }
                    }
                    if self.composer.advance_recall(&self.model, self.window_focused) {
                        self.flush_earlier();
                    }
                    changed = true;
                }
                Update::Status(st) => {
                    if self.model.native_message_ids != st.native_answers {
                        self.model.native_message_ids = st.native_answers.clone();
                        self.model.revision += 1;
                    }
                    self.model.set_streaming(&st.streaming);
                    let was_running = matches!(self.status.run, RunState::Running | RunState::Stopping)
                        || shows_compaction(&self.status);
                    let now_running = matches!(st.run, RunState::Running | RunState::Stopping) || shows_compaction(&st);
                    if !was_running && now_running {
                        self.turn_started = Some(Instant::now());
                    } else if !now_running {
                        self.turn_started = None;
                        self.working_deadline = None;
                    }
                    if st.session.is_some() {
                        self.planned_session = None;
                    }
                    // Not for what the subagents write: their rows in the conversation do not have it.
                    let alike = self.model.native_children.as_ref().is_some_and(|old| {
                        let new = &st.panels.children;
                        old.len() == new.len() && old.iter().zip(new.iter()).all(|(a, b)| a.drawn_alike(b))
                    });
                    if !alike || self.model.agent != st.panels.viewing {
                        if self.model.agent != st.panels.viewing {
                            self.lost_press();
                            if self.native {
                                self.child_box.switch(st.panels.viewing.as_ref());
                                let message = self.message_child.take();
                                self.child_box.focused = message.is_some() && message == st.panels.viewing;
                            }
                            if st.panels.viewing.is_some() {
                                self.composer.hide();
                                let pos = self.ui.switch_chat_transcript(self.anchor(), None);
                                self.root_position.get_or_insert(pos);
                            } else if let Some(mut pos) = self.root_position.take() {
                                if let Some(a) = &mut pos.anchor
                                    && (st.session.as_ref() != Some(&a.session) || !self.locate_message(a))
                                {
                                    pos.anchor = None;
                                }
                                self.ui.switch_chat_transcript(None, Some(pos));
                            }
                            self.conv_menu = None;
                            self.outgoing_focus = None;
                        }
                        self.model.native_children = Some(st.panels.children.clone());
                        self.model.agent.clone_from(&st.panels.viewing);
                        self.model.revision += 1;
                    }
                    self.model.has_earlier = st.has_earlier;
                    self.model.loaded = st.loaded;
                    // Until the session's history is in, what the view shows is not what was seen.
                    self.ui.set_unread_ready(st.loaded && !st.session_sync_pending);
                    let ack = st.acknowledged_operation;
                    self.staged_sends.retain(|s| s.operation > ack);
                    self.adopting_unsent.retain(|s| s.operation > ack);
                    self.staged_take_backs.retain(|s| s.operation > ack);
                    self.asks.sync_answers(&st.answers);
                    if st.wrong_location || st.session_sync_pending {
                        self.asks.suspend();
                    } else {
                        self.asks.update_requests(&st.asks, &st.request_lists);
                        self.asks.set_deadlines(&st.ask_deadlines);
                    }
                    if self.revert.boundary_changed(st.revert.as_ref()) {
                        self.revert.close();
                        self.composer.set_notice(REVERT_CHANGED);
                    } else if st.session_sync_pending || !matches!(st.link, LinkState::Ready { .. }) {
                        self.revert.close();
                    }
                    if st.wrong_location && !self.status.wrong_location {
                        self.browse_on_ready = true;
                    }
                    if let Some(list) = &st.sessions {
                        self.composer.session_results(&st, list);
                    }
                    let picker_changed = !picker_models_equal(&self.status.models, &st.models)
                        || self.status.native_model_unlisted != st.native_model_unlisted
                        || self.status.native_models_note != st.native_models_note;
                    let held = self.holds_messages();
                    if st.panels.work.notice != self.status.panels.work.notice
                        && let Some(reason) = st.panels.work.notice
                    {
                        self.composer.set_notice(reason);
                    }
                    self.status = *st;
                    self.plan.sync(&self.status, self.port.as_ref());
                    if held {
                        self.settle_target_notice();
                    }
                    if picker_changed {
                        self.composer.refresh_model_picker(&self.status);
                    }
                    self.side_question.apply_usage(&mut self.status.panels.context);
                    self.workers.set_dirs(&self.status.worker_dirs);
                    self.workers.want(&self.status.panels.workers, Instant::now());
                    self.workers.fill(&mut self.status.panels.workers);
                    self.mask_workers();
                    self.panel.observe_order(&self.status.panels);
                    self.refresh_work_list();
                    changed = true;
                }
                Update::Undone { taken, given, note } => {
                    self.follow_undo(taken, given, note);
                    changed = true;
                }
                Update::PutBack { id, text } => {
                    self.forget_message(&id);
                    self.settle_target_notice();
                    if !self.composer.put_back(&text) && self.native && !text.is_empty() {
                        self.unadopted_unsent.push(Unsent::draft(text));
                    }
                    changed = true;
                }
            }
        }
        self.model.native_details(&self.status.details);
        if self.panel.native && changed {
            self.panel.sync_shells(&mut self.model, &self.status.panels);
        }
        self.sync_ime_surface(had_preedit);
        changed
    }

    /// Takes the message out of every list that holds it. Whether one did.
    fn forget_message(&mut self, id: &str) -> bool {
        let held = |this: &Self| {
            this.status.outgoing.len()
                + this.staged_sends.len()
                + this.staged_take_backs.len()
                + this.adopting_unsent.len()
                + this.unadopted_unsent.len()
                + this.pending_ops.len()
        };
        let before = held(self);
        self.status.outgoing.retain(|o| o.id != id);
        self.staged_sends.retain(|s| s.record.id != id);
        self.staged_take_backs.retain(|s| s.record.id != id);
        self.adopting_unsent.retain(|s| s.record.id != id);
        self.unadopted_unsent.retain(|u| u.id != id);
        self.pending_ops.retain(|op| op.unsent().id != id);
        held(self) != before
    }

    /// The message box follows an undo or a Redo ([`Update::Undone`]). A draft in the box is never
    /// joined with the message: that waits beside it, as a recovered draft does.
    fn follow_undo(&mut self, taken: Option<Unsent>, given: Option<Unsent>, note: Option<String>) {
        if let Some(taken) = taken
            && !self.forget_message(&taken.id)
        {
            self.composer.take_out(&taken.text);
        }
        let Some(given) = given else { return };
        if self.composer.holds_draft() {
            // At once: nothing else wakes the pane to show it.
            let refused = self.submit_adoptions(vec![given]);
            self.unadopted_unsent.extend(refused);
        } else {
            self.composer.clear_draft();
            self.composer.put_back(&given.text);
        }
        if let Some(note) = note {
            self.composer.set_notice(note);
        }
    }

    #[cfg(test)]
    pub fn draft(&self) -> &str {
        self.composer.text()
    }

    fn outgoing_count(&self) -> usize {
        self.status.outgoing.len()
            + self.staged_sends.iter().filter(|s| !self.status.outgoing.iter().any(|o| o.id == s.record.id)).count()
            + self
                .pending_ops
                .iter()
                .filter(|op| {
                    !matches!(op.kind, StagedOpKind::TakeBack(_))
                        && !self.status.outgoing.iter().any(|o| o.id == op.unsent().id)
                        && !self.staged_sends.iter().any(|s| s.record.id == op.unsent().id)
                })
                .count()
    }

    /// Tells a native port what is still being saved before it is sent, so that a goal's prompt does
    /// not overtake it.
    fn tell_submissions(&self) {
        if self.native {
            let sends = self.pending_ops.iter().filter(|op| !matches!(op.kind, StagedOpKind::TakeBack(_)));
            self.port.submitting(&sends.map(|op| op.unsent().id.clone()).collect::<Vec<_>>());
        }
    }

    /// Stop, in a native tab: what is still being saved goes nowhere by itself afterwards.
    fn stop_submissions(&mut self) {
        if !self.native {
            return;
        }
        for op in &mut self.pending_ops {
            op.stopped = !matches!(op.kind, StagedOpKind::TakeBack(_));
        }
        if let Some((record, true)) = self.handover.take_if(|(_, separate)| *separate) {
            self.hold_native_messages(vec![record]);
        }
        self.handover = None;
    }

    /// Puts what an operation that was not sent took out of the box back into it.
    fn restore_draft(&mut self, record: &Unsent, cleanup: composer::DraftCleanup) {
        match cleanup {
            composer::DraftCleanup::FullDraft => {
                self.composer.put_back(&record.text);
            }
            composer::DraftCleanup::CommandTextOnly => {
                self.composer.put_back_command_text(&record.text.full);
            }
            composer::DraftCleanup::Keep => {}
        }
    }

    /// A message is being saved, sent or taken back.
    fn sends_unsettled(&self) -> bool {
        !self.pending_ops.is_empty()
            || !self.staged_sends.is_empty()
            || !self.staged_take_backs.is_empty()
            || self.status.outgoing.iter().any(|o| {
                matches!(
                    o.state,
                    SendState::Sending | SendState::Cancelling | SendState::CancelUnconfirmed | SendState::Uncertain
                )
            })
    }

    fn has_untagged_staged_ops(&self) -> bool {
        self.pending_ops.iter().any(|op| op.checkpoint_gen.is_none())
    }

    fn has_pending_or_staged_take_back(&self, id: &str) -> bool {
        self.staged_take_backs.iter().any(|u| u.record.id == id)
            || self.pending_ops.iter().any(|op| matches!(&op.kind, StagedOpKind::TakeBack(u) if u.id == id))
    }

    /// The tab's saved row: folder, session, planned session, project, and unsent messages
    /// (keeping `Sending`, `Cancelling`, `Uncertain`, `Failed`, plus staged/pending sends,
    /// staged/pending Take Backs with `cancelling: true`, and unconfirmed adopted prompts;
    /// plus native `Queued` prompts, whose queue exists only in this process).
    pub fn attach(&self) -> Attach {
        let mut unsent: Vec<Unsent> = self
            .status
            .outgoing
            .iter()
            .filter(|o| {
                matches!(
                    o.state,
                    SendState::Sending
                        | SendState::Cancelling
                        | SendState::CancelUnconfirmed
                        | SendState::Uncertain
                        | SendState::Failed(_)
                ) || (self.native && matches!(o.state, SendState::Queued | SendState::Held | SendState::Draft))
            })
            .map(|o| Unsent { id: o.id.clone(), text: o.text.clone(), cancelling: o.state.is_cancelling() })
            .collect();
        for u in self
            .staged_sends
            .iter()
            .map(|s| &s.record)
            .chain(self.pending_ops.iter().map(StagedOp::unsent))
            .chain(self.staged_take_backs.iter().map(|s| &s.record))
            .chain(self.adopting_unsent.iter().map(|s| &s.record))
            .chain(self.unadopted_unsent.iter())
            .chain(self.handover.iter().filter(|(_, separate)| *separate).map(|(record, _)| record))
        {
            if let Some(existing) = unsent.iter_mut().find(|existing| existing.id == u.id) {
                existing.cancelling |= u.cancelling;
            } else {
                unsent.push(u.clone());
            }
        }
        if self.native {
            for u in self.port.native_unsent() {
                if let Some(existing) = unsent.iter_mut().find(|existing| existing.id == u.id) {
                    existing.cancelling |= u.cancelling;
                } else {
                    unsent.push(u);
                }
            }
        }
        Attach {
            folder: self.folder.clone(),
            session: self.status.session.clone(),
            planned_session: if self.status.session.is_some() { None } else { self.planned_session.clone() },
            project: self.status.project.clone(),
            unsent,
        }
    }

    fn operation_token(&mut self) -> u64 {
        let token = self.next_operation;
        self.next_operation += 1;
        token
    }

    fn submit_adoptions(&mut self, unsent: Vec<Unsent>) -> Vec<Unsent> {
        let operation = self.operation_token();
        if !self.port.send(Command::Adopt { operation, unsent: unsent.clone() }) {
            return unsent;
        }
        for mut record in unsent {
            if let Some(existing) = self.adopting_unsent.iter_mut().find(|s| s.record.id == record.id) {
                record.cancelling |= existing.record.cancelling;
                *existing = Submitted { operation, record };
            } else {
                self.adopting_unsent.push(Submitted { operation, record });
            }
        }
        Vec::new()
    }

    /// Tags all newly staged Send/TakeBack operations with the checkpoint generation that must
    /// finish writing to disk before they may be dispatched.
    pub fn tag_staged_ops(&mut self, seq: u64) {
        for op in &mut self.pending_ops {
            if op.checkpoint_gen.is_none() {
                op.checkpoint_gen = Some(seq);
            }
        }
    }

    /// Whether what was staged for `bound` may still go there. A handover's first message was
    /// written for the model the tab is on: it goes there before a pick on the same endpoint takes
    /// effect, and never to a pick.
    fn target_stands(&self, kind: &StagedOpKind, bound: Option<&crate::opencode_chat::types::SendTarget>) -> bool {
        let (Some(bound), Some(picked)) = (bound, self.port.native_target(true)) else { return false };
        if matches!(kind, StagedOpKind::Handover { .. }) {
            return bound.endpoint.fits(&picked.endpoint)
                && self.port.native_target(false).is_some_and(|on| bound.same(&on));
        }
        bound.same(&picked)
    }

    /// Dispatches staged Send/TakeBack operations whose checkpoint generation `<= up_to_gen`.
    /// On `Port::send` refusal, restores a staged Send back into the composer and shows a notice.
    pub fn dispatch_staged_ops(&mut self, up_to_gen: u64) -> bool {
        let mut ready = Vec::new();
        let mut keep = Vec::new();
        for op in self.pending_ops.drain(..) {
            if op.checkpoint_gen.is_some_and(|generation| generation <= up_to_gen) {
                ready.push(op);
            } else {
                keep.push(op);
            }
        }
        self.pending_ops = keep;
        let mut dispatched = false;
        for op in ready {
            // A command has no held form: it would go to the model as text.
            if op.stopped && matches!(op.kind, StagedOpKind::Slash { .. } | StagedOpKind::Compact { .. }) {
                self.restore_draft(op.unsent(), op.kind.draft_cleanup());
                self.composer.set_notice("Stopped before the command ran.");
                continue;
            }
            let operation = self.operation_token();
            let record = op.unsent().clone();
            let id = record.id.clone();
            let take_back = matches!(op.kind, StagedOpKind::TakeBack(_));
            let separate_handover = matches!(op.kind, StagedOpKind::Handover { separate: true, .. });
            let cleanup = op.kind.draft_cleanup();
            let restore_draft = cleanup != composer::DraftCleanup::Keep;
            let compact = matches!(op.kind, StagedOpKind::Compact { .. });
            let command = match op.kind {
                StagedOpKind::TakeBack(_) => Command::TakeBack { operation, id },
                StagedOpKind::Compact { .. } => {
                    Command::Compact { operation, id, raw: restore_draft.then(|| record.text.full.clone()) }
                }
                // Only dispatch to the endpoint, model and effort chosen at submission. A later
                // pick cannot redirect an already checkpointed prompt.
                ref kind if self.native && (op.stopped || !self.target_stands(kind, op.destination.as_deref())) => {
                    if matches!(kind, StagedOpKind::Slash { .. }) {
                        self.restore_draft(&record, cleanup);
                        self.composer.set_notice("The model changed. Run the command again.");
                        continue;
                    }
                    if !op.stopped {
                        self.composer.set_notice(crate::native_chat::TARGET_CHANGED);
                    }
                    Command::Adopt { operation, unsent: vec![record.clone()] }
                }
                StagedOpKind::Handover { .. } => Command::Handover { operation, id, text: record.text.clone() },
                StagedOpKind::Send { .. } => Command::Send { operation, id, text: record.text.clone() },
                StagedOpKind::SendCommitRevert { expected, .. } => {
                    Command::SendCommitRevert { operation, id, text: record.text.clone(), expected: Box::new(expected) }
                }
                StagedOpKind::Slash { name, text, .. } => {
                    if self.native {
                        Command::NativeSlash { operation, id, name, text, prompt: record.text.clone() }
                    } else {
                        Command::Slash { operation, id, name, text, raw: record.text.full.clone() }
                    }
                }
            };
            if self.port.send(command) {
                let submitted = if take_back { &mut self.staged_take_backs } else { &mut self.staged_sends };
                submitted.push(Submitted { operation, record });
                dispatched = true;
            } else {
                if separate_handover {
                    self.hold_native_messages(vec![record]);
                } else {
                    self.restore_draft(&record, cleanup);
                }
                self.composer.set_notice(if take_back {
                    "Could not take back right now — try again."
                } else if separate_handover {
                    "Handover held. Send it from the outgoing list."
                } else if restore_draft {
                    "Could not send right now — the message is still in the box."
                } else if compact {
                    "Could not start compaction right now — try again."
                } else {
                    "Could not send right now — try again."
                });
            }
        }
        dispatched
    }

    /// Rolls back staged Send/TakeBack operations whose checkpoint write failed (`<= up_to_gen`).
    pub fn rollback_staged_ops(&mut self, up_to_gen: u64, notice: &str) -> bool {
        let mut failed = Vec::new();
        let mut keep = Vec::new();
        for op in self.pending_ops.drain(..) {
            if op.checkpoint_gen.is_some_and(|generation| generation <= up_to_gen) {
                failed.push(op);
            } else {
                keep.push(op);
            }
        }
        self.pending_ops = keep;
        if failed.is_empty() {
            return false;
        }
        let had_send = failed.iter().any(|op| !matches!(op.kind, StagedOpKind::TakeBack(_)));
        for op in failed.into_iter().rev() {
            if matches!(op.kind, StagedOpKind::Handover { separate: true, .. }) {
                self.hold_native_messages(vec![op.unsent().clone()]);
            } else {
                self.restore_draft(op.unsent(), op.kind.draft_cleanup());
            }
        }
        if had_send {
            self.composer.set_notice(notice);
        } else {
            self.composer.set_notice("Could not save before taking back — try again.");
        }
        true
    }

    #[cfg(test)]
    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn set_reading(&mut self, reading: Reading) {
        self.ui.set_chat_reading(reading);
    }

    pub fn set_terminal_colours(&mut self, scheme: Scheme) {
        self.terminal_colours = Some(scheme);
        self.diff_colours = Some(look::Diff::from_ansi(&scheme.ansi));
    }

    pub fn set_diff_colours(&mut self, diff: look::Diff) {
        self.diff_colours = Some(diff);
    }

    pub fn set_high_contrast(&mut self, on: bool) {
        self.high_contrast = on;
        self.composer.set_high_contrast(on);
    }

    pub fn set_blink(&mut self, blink: Option<Duration>) {
        self.blink = blink;
    }

    pub fn animating(&self) -> bool {
        self.ui.animating()
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        [
            self.ui.scroll_deadline(),
            self.ui.find_deadline(),
            self.composer.deadline(),
            self.asks.deadline(),
            self.panel.deadline(),
            self.revert.deadline(),
            self.child_box.input.deadline(),
            self.plan.field().deadline(),
            self.find_input.deadline(),
            self.working_deadline,
            self.workers.deadline(),
            self.anim_deadline,
            self.tip.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn find_field_area(&self) -> FieldArea {
        let rect = if self.find_field_rect.w > 0.0 { self.find_field_rect } else { Rect::new(0.0, 0.0, 200.0, 34.0) };
        FieldArea::new(rect, FieldHit { area: rect, face: Face::Ui, size: 13.0, scale: self.scale })
    }

    // Either a paint timer or a hub wake may drain the verification result first.
    fn session_actions(&mut self, now: Instant) -> Vec<HostAction> {
        let mut actions = Vec::new();
        if let Some(check) = &self.status.session_check
            && self.composer.finish_check(check.request)
        {
            match &check.target {
                Ok(target) => actions.push(HostAction::OpenSession(Some(target.clone()))),
                Err(reason) => {
                    self.composer.set_notice(*reason);
                    let action = self.composer.browse_sessions(&self.status);
                    self.handle_composer_action(action, now);
                }
            }
        }
        actions
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        // Leave port updates for the hub wake, where the tab observes attention.
        let mut changed = self.composer.tick(now);
        if let Some(ev) = self.asks.tick(now) {
            changed |= self.handle_ask_event(Some(ev)).is_some();
        }
        changed |= self.plan.tick(now);
        changed |= self.revert.tick(now);
        self.workers.tick(now);
        if self.child_box.input.deadline().is_some() {
            let b = &mut self.child_box;
            let area = b.area();
            changed |= with_gfx(|gfx| b.input.tick(&mut b.field, gfx, area, now)).redraw();
        }
        if self.find_field_rect.w > 0.0 {
            let area = self.find_field_area();
            if let Some(find) = self.ui.find_mut() {
                let o = with_gfx(|gfx| self.find_input.tick(&mut find.field, gfx, area, now));
                changed |= o.redraw();
            }
        }
        if self.working_deadline.is_some_and(|due| now >= due) {
            self.working_deadline = None;
            changed = true;
        }
        if self.anim_deadline.is_some_and(|due| now >= due) {
            self.anim_deadline = None;
            changed = true;
        }
        changed |= self.ui.scroll_tick(now);
        changed |= self.panel.scroll_tick(now);
        changed |= self.tip.tick(now);
        changed
    }

    fn current_ime_surface(&self) -> ImeSurface {
        if self.ui.overlay_open()
            || self.revert_owns_keys()
            || self.panel.overlay_open()
            || self.work_list_open()
            || self.outgoing_focus.is_some()
        {
            ImeSurface::Overlay
        } else if self.find_focused() {
            ImeSurface::Find
        } else if self.composer.picker_has_filter() {
            ImeSurface::PickerFilter
        } else if self.asks.has_focus() {
            ImeSurface::Asks
        } else if self.plan.focused {
            if self.plan.feedback_open() { ImeSurface::PlanFeedback } else { ImeSurface::Plan }
        } else if self.child_box.focused {
            ImeSurface::Child
        } else if self.model.agent.is_some() {
            ImeSurface::Overlay
        } else {
            ImeSurface::Composer
        }
    }

    pub fn has_preedit(&self) -> bool {
        self.plan.field().preedit().is_some()
            || self.child_box.field.preedit().is_some()
            || self.composer.has_preedit()
            || self.asks.has_preedit()
            || self.ui.find().is_some_and(|f| f.field.preedit().is_some())
    }

    pub fn clear_all_preedits(&mut self) -> bool {
        let mut cleared = self.composer.clear_all_preedits();
        cleared |= self.plan.clear_preedits();
        cleared |= self.child_box.input.preedit(&mut self.child_box.field, None).redraw();
        cleared |= self.asks.preedit(None).is_some();
        if let Some(find) = self.ui.find_mut() {
            cleared |= self.find_input.preedit(&mut find.field, None).redraw();
        }
        cleared
    }

    fn sync_ime_surface(&mut self, had_preedit: bool) {
        let next = self.current_ime_surface();
        if next != self.ime_surface {
            if had_preedit || self.has_preedit() {
                self.clear_all_preedits();
                self.ime_cancel_needed = true;
            }
            self.ime_surface = next;
        }
    }

    #[cfg(test)]
    pub fn take_ime_cancel(&mut self) -> bool {
        std::mem::take(&mut self.ime_cancel_needed)
    }

    #[cfg(test)]
    pub fn ime_caret(&self) -> Option<Rect> {
        if self.outgoing_focus.is_some() {
            return None;
        }
        if self.find_focused() && self.find_field_rect.w > 0.0 {
            return Some(self.find_field_rect);
        }
        if self.asks.has_focus() {
            return self.asks.ime_rect();
        }
        if self.plan.focused {
            return self.plan.caret;
        }
        if self.child_box.focused {
            return Some(self.child_box.rect);
        }
        self.composer.ime_caret()
    }

    pub fn focus(&mut self, focused: bool) -> bool {
        let changed = self.window_focused != focused;
        self.window_focused = focused;
        if !focused {
            self.ui.suspend_motion();
            self.working_deadline = None;
            self.tip.hide();
            if self.work_list_open() {
                self.close_work_list();
            }
            return self.lost_press() | self.revert.close() | changed;
        }
        if changed && self.native {
            // A file named here can have come or gone meanwhile.
            self.model.poll();
        }
        changed
    }

    /// Cancels every held drag or button press across the pane without firing actions.
    pub fn lost_press(&mut self) -> bool {
        let mut changed = self.outgoing_pressed.take().is_some()
            || self.find_pressed.take().is_some()
            || self.welcome_pressed.take().is_some();
        changed |= self.composer.cancel();
        changed |= self.side_question.cancel();
        changed |= self.plan.cancel();
        changed |= self.child_box.cancel();
        changed |= self.find_input.cancel();
        changed |= self.revert.cancel_press();
        self.ui.pointer_lost();
        changed |= self.asks.lost().is_some();
        changed |= self.panel.cancel();
        changed
    }

    pub fn pointer_left(&mut self) -> bool {
        self.mouse = (-1.0, -1.0);
        self.outgoing_hover = None;
        self.welcome_hover = None;
        self.tip.hide();
        self.find_hover = None;
        self.composer.pointer_left();
        self.revert.pointer_left();
        self.ui.pointer_left();
        self.asks.pointer_move(-1.0, -1.0, Instant::now());
        self.panel.pointer_left();
        true
    }

    fn notice_lines(&self) -> Vec<(String, bool)> {
        let mut lines = Vec::new();
        if let Some(message) = self.status.notice.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            // One line each, such as several instruction files; a long list is cut, not the chat.
            lines.extend(message.lines().take(4).map(|l| (l.to_owned(), false)));
        }
        if self.model.agent.is_none() && self.composer.recall_waiting() {
            lines.push(("Loading earlier prompts…".into(), false));
        }
        lines.extend(self.status.native_busy.iter().map(|l| (l.clone(), false)));
        if self.model.agent.is_none()
            && let Some(message) = self.composer.limit_notice()
        {
            lines.extend(message.lines().map(|line| (line.to_owned(), true)));
        } else if self.model.agent.is_none()
            && !self.composer.saved_draft().prompt.pictures.is_empty()
            && crate::opencode_chat::types::image_support(self.status.model.as_ref(), &self.status.models).is_none()
        {
            let msg = if self.native {
                "Picture support is not confirmed for this model."
            } else {
                "OpenCode hasn’t confirmed picture support for this model."
            };
            lines.push((msg.into(), false));
        }
        // Without a live request the recovery notice has its own card.
        if !self.asks.is_empty()
            && let Some(note) = self.asks.retained_notice()
        {
            lines.push((format!("{note} Review unfinished work in the tab menu."), true));
        }
        lines
    }

    pub fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, now: Instant, motion: bool, focused: bool) {
        self.scale = p.scale;
        self.window_focused = focused;
        // Every touch of a card draws, and so does the tab's first showing.
        if let Some(command) = self.asks.time_command(now) {
            let _ = self.port.send(command);
        }
        let motion = motion && focused;
        self.anim.begin_frame(now);
        self.anim.set_system_reduced(!motion);

        // Pass diff and terminal colours into Ui (auto-derived from palette if host did not set them).
        let scheme = self.terminal_colours.unwrap_or_else(|| crate::termtheme::scheme("auto", pal));
        let diff = self.diff_colours.unwrap_or_else(|| look::Diff::from_ansi(&scheme.ansi));
        self.ui.set_diff_colours(diff);
        self.ui.set_terminal_colours(scheme);
        self.sync_working(now);

        let side_w = self.panel.width_for(area, &self.status.panels);
        let main_area = Rect::new(area.x, area.y, (area.w - side_w).max(0.0), area.h);
        let side_area =
            if side_w > 0.0 { Rect::new(main_area.right(), area.y, side_w, area.h) } else { Rect::default() };

        let main_area = self.draw_plan(p, pal, main_area, focused);
        let column = self.ui.column_for(main_area.x, main_area.w);
        let (_, box_w) = Composer::column_box(main_area, column);

        let notices = self.notice_lines();
        let notice_line_h = NOTICE_LINE_H * notices.len() as f32;

        let mut outgoing_rows = if self.model.agent.is_some() { vec![] } else { self.measure_outgoing(p, column.1) };
        let raw_outgoing_h: f32 =
            outgoing_rows.iter().map(|r| r.total_h).sum::<f32>() + if outgoing_rows.is_empty() { 0.0 } else { 8.0 };

        let (card_h, card_min) = self.asks.heights(box_w, p);
        // Below the supported pane size, keep the permission notice and
        // Reject reachable. Do not offer Take back without an editable line.
        let has_permission = matches!(self.status.asks.first(), Some(crate::opencode_chat::types::Ask::Permission(_)));
        let room = main_area.h - notice_line_h;
        let decision_room = if has_permission { 36.0 } else { 0.0 };
        let reserve =
            if room >= composer::MIN_HEIGHT + decision_room + STRIP_H { raw_outgoing_h.min(STRIP_H) } else { 0.0 };
        let remaining = (main_area.h - notice_line_h - reserve).max(0.0);
        // Always budget a real text line, including editor padding. A long
        // permission scrolls through its scope instead of hiding the draft.
        let composer_room = if remaining < decision_room + composer::MIN_HEIGHT {
            0.0
        } else if card_h > 0.0 {
            (remaining - card_min - 6.0).max(composer::MIN_HEIGHT).min(remaining)
        } else {
            remaining
        };
        let panel_room = SidePanel::has_room(area);
        let composer_layout = if self.model.agent.is_some() {
            let mut layout = composer::BoxLayout::default();
            layout.total_h = self.child_box.height(&self.status, composer_room, box_w);
            layout
        } else {
            self.composer.measure(p, main_area, column, &self.status, composer_room, panel_room)
        };
        // The pane starts below the title, tabs and banners. Keep the whole card in the space
        // above the composer so its scroll viewport and input bounds are actually on screen.
        let available_card_h = (remaining - composer_layout.total_h).max(0.0);
        let revert_h = if self.revert.is_open() {
            self.revert.height(box_w, p).clamp(0.0, (available_card_h - 6.0).max(0.0))
        } else {
            0.0
        };
        let revert_gap = if revert_h > 0.0 { 6.0 } else { 0.0 };
        let available_asks_h = (available_card_h - revert_h - revert_gap - 6.0).max(0.0);
        let asks_h = card_h.clamp(0.0, available_asks_h);
        let asks_gap = if asks_h > 0.0 { 6.0 } else { 0.0 };

        let empty_welcome = self.is_welcome();
        let welcome_starts_h = if empty_welcome
            && self.native
            && self.model.agent.is_none()
            && matches!(self.status.link, LinkState::Ready { .. })
            && !self.composer.has_any_draft()
        {
            crate::view::chat::welcome::STARTS
        } else {
            0.0
        };
        let bottom_fixed = composer_layout.total_h + notice_line_h + asks_h + asks_gap + revert_h + revert_gap;
        let max_outgoing_h = (main_area.h - bottom_fixed - MIN_CONV_FOR_OUTGOING).max(0.0);
        let outgoing_h = if raw_outgoing_h <= max_outgoing_h { raw_outgoing_h } else { reserve };

        let (
            conv_rect,
            welcome_rect,
            welcome_starts_rect,
            outgoing_rect,
            asks_rect,
            revert_rect,
            composer_top,
            notice_line_rect,
        ) = if empty_welcome {
            let group_h = WELCOME_H + composer_layout.total_h + notice_line_h + welcome_starts_h;
            let top = if main_area.h >= group_h + 24.0 {
                main_area.y + ((main_area.h - group_h) * 0.44).round()
            } else {
                main_area.y + (main_area.h - composer_layout.total_h - notice_line_h - welcome_starts_h).max(0.0)
                    - WELCOME_H
            };
            let welcome = Rect::new(
                column.0,
                top.max(main_area.y),
                column.1,
                WELCOME_H.min((top.max(main_area.y) - main_area.y) + WELCOME_H),
            );
            let comp_top = (welcome.bottom())
                .min(main_area.bottom() - composer_layout.total_h - notice_line_h - welcome_starts_h)
                .max(main_area.y);
            let notice_r = Rect::new(
                composer_layout.box_frame.x + 8.0,
                comp_top + composer_layout.total_h - 6.0,
                (composer_layout.box_frame.w - 16.0).max(0.0),
                notice_line_h,
            );
            let starts_y = comp_top + composer_layout.total_h + notice_line_h;
            let starts_r = if welcome_starts_h > 0.0 && starts_y + welcome_starts_h <= main_area.bottom() + 2.0 {
                Rect::new(column.0, starts_y, column.1, welcome_starts_h)
            } else {
                Rect::default()
            };
            (
                Rect::new(main_area.x, main_area.y, main_area.w, 0.0),
                welcome,
                starts_r,
                Rect::default(),
                Rect::default(),
                Rect::default(),
                comp_top,
                notice_r,
            )
        } else {
            let notice_y = main_area.bottom() - notice_line_h;
            let comp_top = (notice_y - composer_layout.total_h).max(main_area.y);
            let (bx, bw) = Composer::column_box(main_area, column);
            let asks_r = if asks_h > 0.0 {
                Rect::new(bx, (comp_top - asks_gap - asks_h).max(main_area.y), bw, asks_h)
            } else {
                Rect::default()
            };
            let above_asks = if asks_h > 0.0 { asks_r.y } else { comp_top };
            let rev_r = if revert_h > 0.0 {
                Rect::new(bx, (above_asks - revert_gap - revert_h).max(main_area.y), bw, revert_h)
            } else {
                Rect::default()
            };
            let above_cards = if revert_h > 0.0 { rev_r.y } else { above_asks };
            let out_r = if outgoing_h > 0.0 {
                Rect::new(column.0, (above_cards - outgoing_h).max(main_area.y), column.1, outgoing_h)
            } else {
                Rect::default()
            };
            let conv_bottom = if outgoing_h > 0.0 { out_r.y } else { above_cards };
            let conv_r = Rect::new(main_area.x, main_area.y, main_area.w, (conv_bottom - main_area.y).max(0.0));
            let notice_r = Rect::new(bx + 8.0, notice_y - 2.0, (bw - 16.0).max(0.0), notice_line_h);
            (conv_r, Rect::default(), Rect::default(), out_r, asks_r, rev_r, comp_top, notice_r)
        };

        self.layout = PaneLayout { conv: conv_rect, outgoing: outgoing_rect, asks: asks_rect, revert: revert_rect };

        // Ui::draw clears the conversation. Avoid clearing that large surface twice.
        p.fill(Rect::new(area.x, conv_rect.bottom(), area.w, area.h - conv_rect.h), pal.page);
        if side_w > 0. {
            p.fill(Rect::new(conv_rect.right(), area.y, side_w, conv_rect.h), pal.page);
        }

        let popup = self.popup_open();
        self.ui.working_covered = self.usage_open || popup || self.revert.is_open();
        let answer_covered = self.side_question.rect.contains(self.mouse.0, self.mouse.1);
        let bg_mouse = if popup || answer_covered { (-1.0, -1.0) } else { self.mouse };

        self.ui.set_awaiting(self.asks.awaited(&self.model, self.status.session.as_deref()));
        let card = self.status.asks.first().filter(|_| asks_rect.h > 0.0).map(|a| mdshared_ui::anim::Id::new(a.id()));
        let visible = !self.ui.working_covered && !self.ui.overlay_open() && conv_rect.h > 0.;
        self.ui.motion.begin(now, motion && visible, &self.model, outgoing_rows.len(), card);
        // 1. Conversation or empty-chat welcome.
        if welcome_rect.h > 0.0 || conv_rect.h <= 0.0 {
            self.ui.hide_conversation();
        }
        if welcome_rect.h > 0.0 {
            self.draw_welcome(p, pal, welcome_rect);
        } else if conv_rect.h > 0.0 {
            self.ui.set_empty_line(self.empty_conversation_line());
            if std::mem::take(&mut self.child_box.just_sent) {
                self.ui.sent();
            }
            self.ui.draw(p, pal, conv_rect, &mut self.model, bg_mouse, now, motion);
            self.painted_ids = self.message_ids.clone();
            self.flush_earlier();
            self.draw_find_bar(p, pal, conv_rect, focused);
        }

        if self.window_focused && side_w > 0. && self.panel.timer_visible(&self.status.panels) {
            self.working_deadline = Some(now + Duration::from_secs(1));
        } else if !self.ui.working_visible {
            self.working_deadline = None;
        }

        // 2. Outgoing messages directly under the conversation.
        if composer_layout.has_line() {
            self.draw_outgoing(p, pal, outgoing_rect, &mut outgoing_rows, bg_mouse);
        } else {
            self.outgoing_hits.clear();
            self.outgoing_disabled.clear();
            self.outgoing_tips.clear();
            if self.model.agent.is_none() && !has_permission {
                p.text(
                    Face::Ui,
                    12.0,
                    main_area.x + 10.0,
                    main_area.cy(),
                    "Enlarge the window to edit messages.",
                    pal.text,
                    (main_area.w - 20.0).max(0.0),
                );
            }
        }
        self.outgoing_hits.sort_by(|a, b| a.0.y.total_cmp(&b.0.y).then(a.0.x.total_cmp(&b.0.x)));
        if self.outgoing_focus.as_ref().is_some_and(|hit| !self.outgoing_hits.iter().any(|(_, h)| h == hit)) {
            self.outgoing_focus = None;
        }

        // 3. Composer box.
        let composer_focused = focused
            && !self.plan.focused
            && self.outgoing_focus.is_none()
            && !self.find_focused()
            && !self.asks.has_focus()
            && !self.revert.is_open()
            && !self.popup_open();
        if self.model.agent.is_none() {
            self.composer.draw(
                p,
                pal,
                composer_layout,
                composer_top,
                &self.status,
                self.mouse,
                composer_focused,
                &mut self.anim,
                self.blink,
                panel_room,
                side_w > 0.0,
            );
        } else {
            let (x, w) = Composer::column_box(main_area, column);
            let frame = Rect::new(x, composer_top, w, composer_layout.total_h);
            let focused = composer_focused && self.child_box.focused;
            let caret = self.child_box.field.blink_caret(&mut self.anim, "child-message", self.blink, focused);
            self.child_box.draw(p, pal, frame, &self.status, focused, caret, self.scale);
        }
        // A session that is not in this folder opens the picker. Wait for both a live link and the
        // toolbar anchor, and never interrupt a draft begun meanwhile.
        if self.model.agent.is_none() && self.browse_on_ready && matches!(self.status.link, LinkState::Ready { .. }) {
            self.browse_on_ready = false;
            if !self.popup_open()
                && (self.status.wrong_location || (self.composer.prompt().is_empty() && self.status.session.is_none()))
            {
                let action = self.composer.browse_sessions(&self.status);

                self.handle_composer_action(action, now);
            }
        }

        // 4. Each notice has its own line under the composer.
        if notice_line_rect.w > 8.0 {
            for (i, (notice, warning)) in notices.iter().enumerate() {
                let ink = if *warning { pal.warn } else { pal.muted };
                let y = notice_line_rect.y + (i as f32 + 0.5) * NOTICE_LINE_H;
                p.text(Face::Ui, 11.5, notice_line_rect.x, y, notice, ink, notice_line_rect.w);
            }
        }
        // 4b. Starter action pills under the composer on an empty native welcome page.
        self.welcome_hits.clear();
        self.welcome_starts.clear();
        if welcome_starts_rect.h > 0.0 {
            self.draw_welcome_starts(p, pal, welcome_starts_rect, popup);
        } else {
            self.welcome_hover = None;
            self.welcome_pressed = None;
        }

        let composer_box = Rect::new(
            composer_layout.box_frame.x,
            composer_top + composer_layout.box_frame.y,
            composer_layout.box_frame.w,
            composer_layout.box_frame.h,
        );
        if self.model.agent.is_none() {
            self.side_question.layout(p, composer_box, area);
        } else {
            self.side_question.rect = Rect::default();
        }
        let asks_covered = self.asks_covered();
        self.release_covered_ask();
        // 5. Permission / form ask cards drawn after the composer so an open edit menu lies on top.
        self.ui.motion.card().draw(p, asks_rect, |p| {
            self.asks.draw(p, asks_rect, pal, focused && !asks_covered);
        });
        if revert_rect.h > 0.0 {
            self.revert.draw(p, revert_rect, pal, now);
        }

        // 5b. Right-hand session side panel (or collapsed toggle chip when closed).
        let hide_toggle_chip =
            self.native && self.model.agent.is_none() && composer_layout.toolbar.h > 0.0 && panel_room;
        self.sync_boxes();
        self.panel.draw_rail(
            p,
            pal,
            // Without a composer, the bottom corner belongs to any open card.
            if self.model.agent.is_some() { conv_rect } else { main_area },
            side_area,
            composer_box,
            self.ui.motion.sending() || outgoing_rect.h > 0.0 || asks_rect.h > 0.0 || revert_rect.h > 0.0,
            hide_toggle_chip,
            &self.model,
            &self.folder,
            &self.status.panels,
            diff,
            bg_mouse,
            now,
            motion,
        );

        if self.window_focused
            && let Some(request) = self.panel.read_shell(&self.model, &self.status.panels, now)
        {
            let _ = self.port.send(Command::Panel(request));
        }
        // 6. Overlays drawn LAST: conversation menu, find field edit menu, composer pickers/menu, panel modals.
        if let Some(menu) = &mut self.conv_menu {
            menu.draw_in(p, pal, area);
        }
        if self.plan.field().menu_open() {
            self.plan.field_mut().draw_menu(p, pal, area);
        }
        if self.child_box.input.menu_open() {
            self.child_box.input.draw_menu(p, pal, area);
        }
        if self.find_input.menu_open() {
            self.find_input.draw_menu(p, pal, area);
        }
        if self.model.agent.is_none() {
            self.side_question.draw(p, pal);
            self.composer.draw_overlays(p, pal, area, &self.status, &self.model);
        }
        self.panel.draw_overlays(p, pal, area, &self.status.panels, diff, now, motion);
        self.ui.draw_overlay(p, pal, area, &self.model, self.mouse, 10.);
        self.draw_tip(p, pal, area);
        self.anim_deadline = self.anim.end_frame();
    }

    /// The tip of the button under the pointer, or of the one the keyboard is on, where it is now.
    fn draw_tip(&mut self, p: &mut Painter, pal: &Palette, area: Rect) {
        let tip = match self.tip.shown() {
            Some(shown) => self.outgoing_tips.get(shown.key).copied(),
            None => {
                let focused = self.outgoing_focus.as_ref().filter(|_| self.window_focused);
                let at = focused.and_then(|f| self.outgoing_hits.iter().find(|(_, h)| h == f)).map(|(r, _)| *r);
                at.and_then(|at| self.outgoing_tips.iter().find(|(r, _)| *r == at).copied())
            }
        };
        let Some((anchor, text)) = tip else {
            // A shown tip whose button is gone goes; one still waiting for its delay stays.
            if self.tip.shown().is_some() {
                self.tip.hide();
            }
            return;
        };
        mdshared_ui::overlay::Bubble::tip_wrapped(p, text, anchor, area.right(), area.bottom(), TIP_W).draw(p, pal);
    }

    fn is_welcome(&self) -> bool {
        self.status.session.is_none()
            && self.ui.viewer().is_none()
            && self.model.items.is_empty()
            && self.status.outgoing.is_empty()
            && self.staged_sends.is_empty()
            && self.status.asks.is_empty()
            && !self.revert.is_open()
            && self.status.revert.is_none()
            && !shows_compaction(&self.status)
    }

    fn empty_conversation_line(&self) -> Option<&'static str> {
        if self.model.agent.is_some() {
            return Some(if self.status.panels.child_error {
                "Could not read agent history. Go back and reopen to retry."
            } else if self.model.loaded {
                "No messages yet"
            } else {
                "Reading agent history…"
            });
        }
        if !self.model.items.is_empty() || !self.status.outgoing.is_empty() || !self.staged_sends.is_empty() {
            return None;
        }
        match self.status.link {
            LinkState::Connecting if self.native => Some("Opening the native agent…"),
            LinkState::Starting if self.native => Some("Starting the native agent…"),
            LinkState::Connecting => Some("Connecting to OpenCode…"),
            LinkState::Starting => Some("Starting OpenCode…"),
            _ if self.status.session.is_some() => None,
            _ if !self.status.loaded => Some("Reading the conversation…"),
            _ => None,
        }
    }

    fn draw_welcome(&self, p: &mut Painter, pal: &Palette, area: Rect) {
        let clip = p.clip(area);
        let folder_str = self.folder.display().to_string();
        let name = self.folder.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("this folder");
        let heading = if self.native && matches!(self.status.link, LinkState::Connecting) {
            "Getting the native agent ready…".into()
        } else if self.native {
            format!("What should the agent do in {name}?")
        } else {
            format!("What should OpenCode do in {name}?")
        };
        let size = if p.measure(Face::Semibold, 24.0, &heading) <= area.w { 24.0 } else { 19.0 };
        let hw = p.measure(Face::Semibold, size, &heading).min(area.w);
        let mut y = area.y + 16.0;
        p.text(Face::Semibold, size, area.x + (area.w - hw) / 2.0, y + 14.0, &heading, pal.text, hw + 1.0);
        y += 34.0;

        let mut facts = folder_str;
        if let Some(cur) = &self.status.model {
            let model_name = self
                .status
                .models
                .iter()
                .find(|m| m.provider == cur.provider && m.id == cur.id)
                .map(|m| if m.name.is_empty() { m.id.as_str() } else { m.name.as_str() })
                .map_or_else(|| claude_switch_core::config::shown_model(&cur.id), Into::into);
            facts.push_str("  ·  ");
            facts.push_str(&model_name);
            if let Some(v) = &cur.variant
                && !v.is_empty()
            {
                facts.push_str(" (");
                facts.push_str(v);
                facts.push(')');
            }
        }
        let fw = p.measure(Face::Ui, 13.0, &facts).min(area.w);
        p.text(Face::Ui, 13.0, area.x + (area.w - fw) / 2.0, y + 10.0, &facts, pal.muted, fw + 1.0);
        y += 26.0;

        if matches!(self.status.link, LinkState::Ready { .. }) {
            let hint = "Describe a task, / for commands, @ for files";
            let hint_w = p.measure(Face::Ui, 12.0, hint).min(area.w);
            p.text(Face::Ui, 12.0, area.x + (area.w - hint_w) / 2.0, y + 8.0, hint, pal.faint, hint_w + 1.0);
        }
        p.restore(clip);
    }

    fn sync_working(&mut self, now: Instant) {
        let asking = !self.status.asks.is_empty();
        self.ui.hide_working(asking);
        let panels = &self.status.panels;
        let mut idle_work = None;
        if self.native && self.model.agent.is_none() {
            let agents = panels.children.iter().filter(|c| c.state.active()).count();
            let workers = panels.workers.iter().filter(|w| w.live()).count();
            self.ui.set_running_work(agents, workers);
            if agents == 0 && workers > 0 && self.status.run == RunState::Idle && !shows_compaction(&self.status) {
                // The answer is complete, and the count needs its line.
                idle_work = Some(if workers == 1 { "A worker is running" } else { "Workers are running" });
            }
        }
        if self.model.agent.is_some()
            || idle_work.is_some()
            || !shows_compaction(&self.status)
                && self.status.panels.children.iter().any(|c| c.state.active())
                && self.status.run == RunState::Idle
        {
            let waiting = self.model.agent.is_none();
            let label = idle_work.unwrap_or("Waiting for subagents");
            self.ui.set_working(waiting.then(|| Footer { label: label.into(), stop: None }));
            self.clear_working_detail();
            self.working_deadline = None;
            return;
        }
        let compacting = shows_compaction(&self.status);
        if compacting || matches!(self.status.run, RunState::Running | RunState::Stopping) {
            let since = *self.turn_started.get_or_insert(now);
            let age = now.saturating_duration_since(since).as_secs();
            let elapsed = format_elapsed(age);
            let label = if self.status.run == RunState::Stopping {
                format!("Stopping… ({elapsed})")
            } else if compacting {
                format!("Compacting… ({elapsed})")
            } else if let Some(retry) = &self.status.retry {
                if retry.max > 0 {
                    format!("Retrying ({}/{})… ({elapsed})", retry.attempt, retry.max)
                } else {
                    format!("Retrying… ({elapsed})")
                }
            } else {
                format!("Working… ({elapsed})")
            };
            self.ui.set_working(Some(Footer { label, stop: None }));
            // What runs now, timed on the same redraws as the turn's own timer.
            if self.status.run == RunState::Running && !compacting {
                let activity = workers::with_workers(&self.status.activity, &self.status.panels.workers);
                if let Some(detail) = self.working_detail.update(&activity, now) {
                    self.ui.set_working_detail(detail);
                }
            } else {
                self.clear_working_detail();
            }
            self.working_deadline = (!asking && self.window_focused).then(|| since + Duration::from_secs(age + 1));
        } else {
            self.ui.set_working(None);
            self.clear_working_detail();
            self.working_deadline = None;
        }
    }

    fn clear_working_detail(&mut self) {
        self.working_detail.reset();
        self.ui.set_working_detail(None);
    }

    fn measure_outgoing(&self, p: &mut Painter, col_w: f32) -> Vec<OutgoingRowLayout> {
        let mut staged_items: Vec<Outgoing> = self
            .staged_sends
            .iter()
            .filter(|s| !self.status.outgoing.iter().any(|o| o.id == s.record.id))
            .map(|s| Outgoing { id: s.record.id.clone(), text: s.record.text.clone(), state: SendState::Sending })
            .collect();
        for op in &self.pending_ops {
            let s = op.unsent();
            if !matches!(op.kind, StagedOpKind::TakeBack(_))
                && !self.status.outgoing.iter().any(|o| o.id == s.id)
                && !staged_items.iter().any(|o| o.id == s.id)
            {
                staged_items.push(Outgoing { id: s.id.clone(), text: s.text.clone(), state: SendState::Sending });
            }
        }
        let mut out = Vec::with_capacity(self.status.outgoing.len() + staged_items.len());
        let gate = self.send_now_gate();
        for item in self.status.outgoing.iter().chain(&staged_items) {
            let mut bubble_text = single_line_preview(&item.text, OUTGOING_BUBBLE_CHARS);
            match item.text.pictures.len() {
                0 => (),
                1 => bubble_text.insert_str(0, "[Picture] "),
                n => bubble_text.insert_str(0, &format!("[{n} pictures] ")),
            }
            if item.text.unavailable {
                bubble_text.insert_str(0, "[Picture unavailable] ");
            }
            let effective_state = if self.has_pending_or_staged_take_back(&item.id) {
                &SendState::Cancelling
            } else if self.staged_sends.iter().any(|s| s.record.id == item.id) {
                &SendState::Sending
            } else {
                &item.state
            };
            let by_itself = self
                .goes_by_itself(&item.id)
                .filter(|_| matches!(effective_state, SendState::Held | SendState::Queued));
            let (note, warn, buttons) = match effective_state {
                _ if let Some(why) = by_itself => {
                    (why.to_owned(), false, vec![(OutgoingHit::TakeBack(item.id.clone()), "Take back")])
                }
                SendState::Sending => ("Sending…".to_owned(), false, Vec::new()),
                SendState::Queued => {
                    let note =
                        if self.status.sending_now { SEND_NOW_NOTE } else { "Queued: goes in after the current step" };
                    let mut buttons = Vec::new();
                    if self.native {
                        let label = if self.status.can_move_foreground {
                            "Send without stopping"
                        } else {
                            "Waits for this step"
                        };
                        buttons.push((OutgoingHit::MoveForeground(item.id.clone()), label));
                    }
                    buttons.push((OutgoingHit::SendNow(item.id.clone()), SEND_NOW_LABEL));
                    buttons.push((OutgoingHit::TakeBack(item.id.clone()), "Take back"));
                    (note.to_owned(), false, buttons)
                }
                SendState::Held => (
                    if self.status.sending_now {
                        HELD_SENDING_NOTE
                    } else if self.status.native_sends_redo.contains(&item.id) {
                        NATIVE_REDO_NOTE
                    } else if self.native {
                        NATIVE_HELD_NOTE
                    } else {
                        HELD_NOTE
                    }
                    .to_owned(),
                    false,
                    vec![
                        (OutgoingHit::SendNow(item.id.clone()), HELD_LABEL),
                        (OutgoingHit::TakeBack(item.id.clone()), "Take back"),
                    ],
                ),
                SendState::Draft => (
                    draft_label(&item.id).to_owned(),
                    false,
                    vec![
                        (OutgoingHit::TakeBack(item.id.clone()), "Put in the message box"),
                        (OutgoingHit::DiscardDraft(item.id.clone()), "Discard"),
                    ],
                ),
                SendState::Cancelling => ("Taking back…".to_owned(), false, Vec::new()),
                SendState::CancelUnconfirmed => (
                    "Could not confirm Take Back.".to_owned(),
                    true,
                    vec![(OutgoingHit::TakeBack(item.id.clone()), "Try Take Back again")],
                ),
                SendState::Uncertain if item.id.starts_with(crate::opencode_chat::types::ACTION_ID_PREFIX) => (
                    "Check the conversation before running this again.".to_owned(),
                    true,
                    vec![(OutgoingHit::TakeBack(item.id.clone()), "Take back")],
                ),
                SendState::Uncertain => (
                    if self.native {
                        "The native agent may not have received this.".to_owned()
                    } else {
                        "OpenCode may not have received this.".to_owned()
                    },
                    true,
                    vec![
                        (OutgoingHit::Resend(item.id.clone()), "Send again"),
                        (OutgoingHit::TakeBack(item.id.clone()), "Take back"),
                    ],
                ),
                SendState::Failed(reason) => {
                    let msg = if reason.trim().is_empty() {
                        "Could not send this message.".to_owned()
                    } else {
                        reason.trim().to_owned()
                    };
                    (
                        msg,
                        true,
                        vec![
                            (OutgoingHit::Resend(item.id.clone()), "Send again"),
                            (OutgoingHit::TakeBack(item.id.clone()), "Take back"),
                        ],
                    )
                }
            };
            let measured_btns: Vec<OutButton> = buttons
                .into_iter()
                .map(|(hit, label)| {
                    let w = (p.measure(Face::Semibold, 11.5, label) + 18.0).ceil();
                    let mut button = OutButton::new(hit, label, w);
                    if matches!(button.hit, OutgoingHit::MoveForeground(_)) {
                        let (enabled, tip) = send_now_button(&gate, &self.status.run, effective_state);
                        button.enabled = enabled && self.status.can_move_foreground;
                        button.tip = Some(if !self.status.can_move_foreground {
                            MOVE_WAIT
                        } else if enabled {
                            MOVE_TIP
                        } else {
                            tip
                        });
                    }
                    if matches!(button.hit, OutgoingHit::SendNow(_)) {
                        let (enabled, tip) = send_now_button(&gate, &self.status.run, effective_state);
                        button.enabled = enabled;
                        button.tip = Some(tip);
                    }
                    if self.native && gate.on_its_way && matches!(button.hit, OutgoingHit::Resend(_)) {
                        button.enabled = false;
                        button.tip = Some(crate::opencode_chat::types::EARLIER_SAVING);
                    }
                    button
                })
                .collect();
            let btns_w: f32 =
                measured_btns.iter().map(|b| b.w).sum::<f32>() + 6.0 * measured_btns.len().saturating_sub(1) as f32;
            let note_w = 16.0 + p.measure(Face::Ui, 11.5, &note);
            let gap = if measured_btns.is_empty() { 0.0 } else { 10.0 };
            let stacked = !measured_btns.is_empty() && (note_w + gap + btns_w > col_w);
            let note_h = if stacked || note_w > col_w {
                p.paragraph_height(Face::Ui, 11.5, (col_w - 18.0).max(60.0), &note).ceil().max(18.0)
            } else {
                OUTGOING_BTN_H
            };
            let controls_h = if stacked { note_h + 4.0 + OUTGOING_BTN_H } else { note_h.max(OUTGOING_BTN_H) };
            let total_h = OUTGOING_BUBBLE_H + 5.0 + controls_h + 8.0;
            out.push(OutgoingRowLayout {
                first_line: if item.text.pictures.is_empty() && !item.text.unavailable {
                    item.text.lines().next().unwrap_or_default().chars().take(OUTGOING_BUBBLE_CHARS).collect()
                } else {
                    bubble_text.clone()
                },
                strip_label: match effective_state {
                    _ if by_itself.is_some() => Some("Waiting"),
                    SendState::Queued => Some("Queued"),
                    SendState::Held => Some("Not sent"),
                    SendState::Draft => Some(draft_label(&item.id)),
                    SendState::Uncertain | SendState::CancelUnconfirmed => Some("Not confirmed"),
                    SendState::Failed(_) => Some("Unsent"),
                    _ => None,
                },
                bubble_text,
                note,
                warn,
                buttons: measured_btns,
                stacked,
                note_h,
                total_h,
            });
        }
        out
    }

    fn draw_outgoing(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        rows: &mut [OutgoingRowLayout],
        mouse: (f32, f32),
    ) {
        self.outgoing_hits.clear();
        self.outgoing_disabled.clear();
        self.outgoing_tips.clear();
        self.outgoing_last_start = if area.h <= STRIP_H { rows.len().saturating_sub(1) } else { 0 };
        self.outgoing_first = self.outgoing_first.min(self.outgoing_last_start);
        if self.outgoing_last_start == 0 {
            self.outgoing_delta = 0.0;
        }
        if rows.is_empty() || area.h <= 0.0 || area.w <= 0.0 {
            self.outgoing_focus = None;
            return;
        }
        let clip = p.clip(area);
        let edge = look::edge(pal);
        if area.h <= STRIP_H {
            let count_rows = rows.len();
            let row = &mut rows[self.outgoing_first];
            let mut buttons = Vec::new();
            if count_rows > 1 {
                buttons.push(OutButton::new(OutgoingHit::Previous, "Previous", 70.0));
                buttons.push(OutButton::new(OutgoingHit::Next, "Next", 48.0));
            }
            buttons.append(&mut row.buttons);
            let row = &*row;
            let label = row.strip_label.unwrap_or(&row.note);
            let count = format!("{label} {} of {}", self.outgoing_first + 1, count_rows);
            let count_w = p.measure(Face::Semibold, 12.0, &count).ceil();
            let space = area.w - buttons.iter().map(|b| b.w + 6.0).sum::<f32>();
            p.rbox(area, 8.0, pal.field);
            p.text(
                Face::Semibold,
                12.0,
                area.x + 8.0,
                area.cy(),
                &count,
                if row.warn { pal.warn } else { pal.text },
                (space - 8.0).max(0.0),
            );
            let preview = Rect::new(area.x + 18.0 + count_w, area.y, (space - count_w - 20.0).max(0.0), area.h);
            let entrance =
                if self.outgoing_first + 1 == count_rows { self.ui.motion.outgoing() } else { Default::default() };
            entrance.draw(p, preview, |p| {
                p.text(Face::Ui, 12.5, preview.x, preview.cy(), &row.first_line, pal.muted, preview.w);
            });
            self.draw_outgoing_buttons(p, pal, area, area.cy() - OUTGOING_BTN_H / 2.0, buttons, mouse);
            p.restore(clip);
            return;
        }
        let max_bubble_w = (area.w * 0.78).floor().max(80.0).min(area.w);
        let mut y = area.y + 4.0;
        let count_rows = rows.len();
        for (i, row) in rows.iter_mut().enumerate().skip(self.outgoing_first) {
            // Its buttons go into this frame's hit lists.
            let buttons = std::mem::take(&mut row.buttons);
            let row = &*row;
            if y + OUTGOING_BUBBLE_H > area.bottom() {
                break;
            }
            let bw = (p.measure(Face::Ui, 13.5, &row.bubble_text) + 32.0).clamp(80.0_f32.min(area.w), max_bubble_w);
            let bubble = Rect::new(area.right() - bw, y, bw, OUTGOING_BUBBLE_H);
            let border = if row.warn { mix(edge, pal.warn, 0.55) } else { edge };
            let entrance = if i + 1 == count_rows { self.ui.motion.outgoing() } else { Default::default() };
            entrance.draw(p, bubble, |p| {
                p.frame(bubble, (OUTGOING_BUBBLE_H / 2.0).min(16.0), pal.page, border);
                p.text(
                    Face::Ui,
                    13.5,
                    bubble.x + 16.0,
                    bubble.cy(),
                    &row.bubble_text,
                    pal.muted,
                    (bubble.w - 32.0).max(0.0),
                );
            });
            let icon = if row.warn { glyph::WARN } else { glyph::RECENT };
            let note_ink = if row.warn { pal.warn } else { pal.muted };
            let note_top = bubble.bottom() + 5.0;

            if row.stacked {
                let text_w = (area.w - 18.0).max(60.0);
                let line_w = p.measure(Face::Ui, 11.5, &row.note).min(text_w);
                let start_x = (area.right() - line_w - 16.0).max(area.x);
                p.icon(icon, 11.5, start_x + 6.0, note_top + 8.0, note_ink);
                p.paragraph(
                    Face::Ui,
                    11.5,
                    start_x + 16.0,
                    note_top,
                    (area.right() - start_x - 16.0).max(0.0),
                    &row.note,
                    note_ink,
                );
                let btn_y = note_top + row.note_h + 4.0;
                self.draw_outgoing_buttons(p, pal, area, btn_y, buttons, mouse);
            } else {
                let btns_w: f32 =
                    buttons.iter().map(|b| b.w).sum::<f32>() + 6.0 * buttons.len().saturating_sub(1) as f32;
                let gap = if buttons.is_empty() { 0.0 } else { 10.0 };
                let nw = p.measure(Face::Ui, 11.5, &row.note);
                let avail_note = (area.w - btns_w - gap - 18.0).max(0.0);
                let shown_nw = nw.min(avail_note);
                let cy = note_top + OUTGOING_BTN_H / 2.0;

                if nw > avail_note && buttons.is_empty() {
                    let start_x = area.x;
                    p.icon(icon, 11.5, start_x + 6.0, note_top + 8.0, note_ink);
                    p.paragraph(
                        Face::Ui,
                        11.5,
                        start_x + 16.0,
                        note_top,
                        (area.w - 16.0).max(0.0),
                        &row.note,
                        note_ink,
                    );
                } else {
                    let note_right = area.right() - btns_w - gap;
                    let text_x = (note_right - shown_nw).max(area.x + 16.0);
                    p.icon(icon, 11.5, text_x - 10.0, cy, note_ink);
                    p.text(Face::Ui, 11.5, text_x, cy, &row.note, note_ink, shown_nw + 2.0);
                }
                if !buttons.is_empty() {
                    self.draw_outgoing_buttons(p, pal, area, note_top, buttons, mouse);
                }
            }
            y += row.total_h;
        }
        p.restore(clip);
    }

    fn draw_outgoing_buttons(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        clip_area: Rect,
        y: f32,
        buttons: Vec<OutButton>,
        mouse: (f32, f32),
    ) {
        let edge = look::edge(pal);
        let mut x = clip_area.right();
        for OutButton { hit, label, w, enabled, tip } in buttons.into_iter().rev() {
            x -= w;
            let r = Rect::new(x, y, w, OUTGOING_BTN_H);
            if r.x < clip_area.x
                || r.right() > clip_area.right()
                || r.y < clip_area.y
                || r.bottom() > clip_area.bottom()
            {
                x -= 6.0;
                continue;
            }
            if let Some(tip) = tip {
                self.outgoing_tips.push((r, tip));
            }
            if !enabled {
                // Shown so the choice is known, but it takes no click and no keyboard focus.
                p.frame(r, OUTGOING_BTN_H / 2.0, pal.page, edge);
                p.text_center(Face::Semibold, 11.5, r, label, pal.faint);
                self.outgoing_disabled.push((r, hit));
                x -= 6.0;
                continue;
            }
            let hot = r.contains(mouse.0, mouse.1);
            let pressed = hot && self.outgoing_pressed.as_ref() == Some(&hit);
            let primary = matches!(hit, OutgoingHit::Resend(_));
            let fill = if pressed {
                pal.press
            } else if hot {
                pal.hover
            } else {
                pal.page
            };
            let border = if self.outgoing_focus.as_ref() == Some(&hit) {
                pal.accent
            } else if primary && !pressed {
                mix(edge, pal.accent, 0.45)
            } else {
                edge
            };
            let ink = if hot || primary { pal.text } else { pal.muted };
            p.frame(r, OUTGOING_BTN_H / 2.0, fill, border);
            p.text_center(Face::Semibold, 11.5, r, label, ink);
            self.outgoing_hits.push((r, hit));
            x -= 6.0;
        }
    }

    fn draw_find_bar(&mut self, p: &mut Painter, pal: &Palette, conv_area: Rect, window_focused: bool) {
        self.find_hits.clear();
        self.find_field_rect = Rect::default();
        let popup_open = self.popup_open();
        let hover = self.find_hover.filter(|_| !popup_open);
        let Some(find) = self.ui.find_mut() else { return };
        let bar = FindBar::layout(conv_area);
        if bar.card.w < 52.0 {
            return;
        }
        let focused = window_focused && find.focused && !popup_open;
        let caret_on = find.field.blink_caret(&mut self.anim, "opencode-find-caret", self.blink, focused);
        let clip = p.clip(conv_area);
        let invalid = find.invalid().is_some();
        let edge = if invalid {
            pal.danger
        } else if focused {
            pal.accent
        } else {
            pal.popup_line
        };
        p.frame(bar.card, 6.0, pal.popup, edge);
        p.icon(glyph::SEARCH, 14.0, bar.icon.cx(), bar.icon.cy(), pal.muted);
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        let placeholder = if find.options.regex { "Find (regular expression)" } else { "Find" };
        find.field.draw(p, bar.field, Face::Ui, 13.0, &colors, placeholder, focused, caret_on);
        self.find_field_rect = bar.field;
        let count = find.count();
        let none = invalid || (find.matches().is_empty() && !find.field.is_empty());
        p.text(
            Face::Ui,
            12.0,
            bar.count.x,
            bar.count.cy(),
            &count,
            if none { pal.danger } else { pal.muted },
            bar.count.w,
        );

        let draw_btn = |p: &mut Painter, r: Rect, control: FindControl, on: bool, hover: Option<FindControl>| {
            if on {
                p.rbox(r, 5.0, mix(pal.popup, pal.accent, 0.28));
            } else if hover == Some(control) {
                p.rbox(r, 5.0, pal.hover);
            }
        };
        let o = find.options;
        let ink = |on: bool| if on { pal.text } else { pal.muted };
        draw_btn(p, bar.case, FindControl::Case, o.match_case, hover);
        p.text_center(Face::Ui, 12.0, bar.case, "Aa", ink(o.match_case));
        draw_btn(p, bar.word, FindControl::Word, o.whole_word, hover);
        let word = Rect::new(bar.word.x, bar.word.y - 1.0, bar.word.w, bar.word.h);
        p.text_center(Face::Ui, 12.0, word, "ab", ink(o.whole_word));
        p.fill(Rect::new(bar.word.x + 8.0, bar.word.bottom() - 7.0, bar.word.w - 16.0, 1.0), ink(o.whole_word));
        draw_btn(p, bar.regex, FindControl::Regex, o.regex, hover);
        p.text_center(Face::Mono, 12.0, bar.regex, ".*", ink(o.regex));
        for (r, control, icon) in [
            (bar.previous, FindControl::Previous, glyph::UP),
            (bar.next, FindControl::Next, glyph::DOWN),
            (bar.close, FindControl::Close, glyph::CLOSE),
        ] {
            draw_btn(p, r, control, false, hover);
            let ic = if control != FindControl::Close && find.matches().is_empty() { pal.faint } else { pal.text };
            p.icon(icon, 14.0, r.cx(), r.cy(), ic);
        }
        p.restore(clip);

        self.find_hits.push((bar.card, FindControl::Field));
        self.find_hits.push((bar.field, FindControl::Text));
        for (r, control) in [
            (bar.case, FindControl::Case),
            (bar.word, FindControl::Word),
            (bar.regex, FindControl::Regex),
            (bar.previous, FindControl::Previous),
            (bar.next, FindControl::Next),
            (bar.close, FindControl::Close),
        ] {
            self.find_hits.push((r, control));
        }
    }

    fn popup_open(&self) -> bool {
        self.popup_above_asks() || self.asks.menu_open()
    }

    fn popup_above_asks(&self) -> bool {
        self.conv_menu.is_some()
            || self.plan.field().menu_open()
            || self.child_box.input.menu_open()
            || self.find_input.menu_open()
            || self.composer.popup_open()
            || self.ui.overlay_open()
            || self.panel.overlay_open()
    }

    /// Permission review, focus and dispatch share the same visibility gate.
    fn asks_covered(&self) -> bool {
        let ask = self.layout.asks;
        let side = self.side_question.rect;
        self.popup_above_asks()
            || self.usage_open
            || self.revert.is_open()
            || self.ui.motion.card_entering()
            || (side.w > 0.
                && side.h > 0.
                && ask.w > 0.
                && ask.h > 0.
                && side.x < ask.right()
                && ask.x < side.right()
                && side.y < ask.bottom()
                && ask.y < side.bottom())
    }

    fn release_covered_ask(&mut self) {
        if self.asks_covered() {
            let _ = self.asks.lost();
            self.asks.clear_focus();
        }
    }

    fn find_focused(&self) -> bool {
        self.ui.find().is_some_and(|f| f.focused)
    }

    fn revert_owns_keys(&self) -> bool {
        self.revert.is_open() && !self.find_focused() && !self.asks.has_focus() && !self.popup_open()
    }

    fn focus_revert(&mut self) {
        self.asks.clear_focus();
        self.blur_find();
        self.ui.pointer_lost();
    }

    fn redo(&mut self, expected: RevertInfo, restore_files: bool) {
        if self.status.revert.as_ref().is_none_or(|current| !current.same_boundary(&expected)) {
            self.composer.set_notice(REVERT_CHANGED);
        } else if !self.port.send(Command::RevertClear { expected, restore_files }) {
            self.composer.set_notice("Could not redo right now — try again.");
        }
    }

    fn blur_find(&mut self) {
        if let Some(find) = self.ui.find_mut() {
            find.focused = false;
        }
        self.find_input.close_menu();
    }

    fn locate_message(&self, anchor: &mut crate::view::ChatAnchor) -> bool {
        let Some(message) = &anchor.message else { return false };
        let Some((&offset, _)) = self.message_ids.iter().find(|(_, id)| *id == message) else { return false };
        anchor.item().offset = offset;
        true
    }

    fn flush_earlier(&mut self) {
        if self.model.take_earlier_requested() {
            if self.port.send(Command::Earlier) {
                self.earlier_pending = true;
            } else {
                self.composer.set_notice("Could not load earlier messages right now — try again.");
            }
        }
    }

    /// The box can take a Quote reply of the selection: not a subagent's read-only transcript,
    /// drawn, and with room for the quote under the draft limit.
    fn takes_quote(&self) -> bool {
        self.model.agent.is_none() && self.ui.selected_text().is_some_and(|s| self.composer.takes_quote(&s))
    }

    /// The conversation menu's Quote reply: the selection, as Copy gives it, quoted at the end of
    /// the box (`view::quote`), which takes the keyboard from the conversation, a card or Find.
    fn quote_reply(&mut self, now: Instant) -> Option<PaneEvent> {
        let Some(selection) = self.ui.selected_text().filter(|_| self.takes_quote()) else {
            return Some(PaneEvent::Redraw);
        };
        let action = self.composer.quote(&selection);
        if matches!(action, ComposerAction::Inserted) {
            self.asks.clear_focus();
            self.blur_find();
        }
        self.handle_composer_action(action, now).or(Some(PaneEvent::Redraw))
    }

    fn handle_composer_action(&mut self, action: ComposerAction, now: Instant) -> Option<PaneEvent> {
        if self.model.agent.is_some() {
            return None;
        }
        if self.native
            && let ComposerAction::RunSlash { name, text, cleanup, .. } = &action
            && name.eq_ignore_ascii_case(crate::native_chat::BTW)
        {
            if text.is_empty() {
                self.composer.set_notice("Type /btw followed by your question.");
            } else if self.side_question.job.is_some() {
                self.side_question.open = true;
                self.composer.set_notice("A side question is already running.");
            } else if let Some(job) = self.port.ask_side_question(text.clone()) {
                if *cleanup != composer::DraftCleanup::Keep {
                    self.composer.clear_command_text_keep_attachments();
                }
                self.side_question.start(job);
            } else {
                self.composer.set_notice("Could not start the side question.");
            }
            return Some(PaneEvent::Redraw);
        }
        if self.status.session_sync_pending
            && matches!(
                action,
                ComposerAction::Send { .. }
                    | ComposerAction::RunSlash { .. }
                    | ComposerAction::Compact { .. }
                    | ComposerAction::Undo
                    | ComposerAction::Redo
            )
        {
            // The history banner updates itself on recovery. A composer notice
            // would linger after the draft becomes sendable.
            if self.status.history_failed || (self.status.session.is_some() && !self.status.loaded) {
                return Some(PaneEvent::Redraw);
            }
            let fallback = if self.native {
                "Waiting for the native agent to synchronize the session and staged undo."
            } else {
                "Waiting for OpenCode to synchronize the session and staged undo."
            };
            self.composer.set_notice(self.status.notice.as_deref().unwrap_or(fallback));
            return Some(PaneEvent::Redraw);
        }
        match action {
            ComposerAction::ChoosePictures => Some(PaneEvent::ChoosePictures),
            ComposerAction::Unused => None,
            ComposerAction::Taken => None,
            ComposerAction::Redraw => Some(PaneEvent::Redraw),
            ComposerAction::Inserted => {
                self.ui.blur();
                Some(PaneEvent::Redraw)
            }
            ComposerAction::Send { prompt: text, cleanup } => {
                if self.hold_for_idle_offer() {
                    return Some(PaneEvent::Redraw);
                }
                if cleanup == composer::DraftCleanup::Keep {
                    if self.status.revert.is_some() {
                        self.composer
                            .set_notice("An undo is staged — Redo first, or send a new prompt to commit the undo.");
                    } else {
                        self.stage_prompt_with_cleanup(text, false, cleanup);
                    }
                } else if !self.confirm_send(text.clone(), None, now) {
                    self.stage_prompt(text, false);
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::RunSlash { name, text, raw, prompt, cleanup } => {
                if self.status.revert.is_some() {
                    self.composer
                        .set_notice("An undo is staged — Redo first, or send a new prompt to commit the undo.");
                    return Some(PaneEvent::Redraw);
                }
                if self.status.session.is_none() && self.planned_session.is_none() {
                    self.planned_session = Some(crate::opencode_chat::new_session_id());
                }
                let record = match prompt {
                    Some(prompt) => Unsent::new(crate::opencode_chat::new_message_id(), prompt),
                    None => action_record(raw),
                };
                self.stage_send(StagedOpKind::Slash { record, name, text, cleanup });
                Some(PaneEvent::Redraw)
            }
            ComposerAction::RunOwn(line) => {
                let outgoing_count = self.outgoing_count();
                let next = self.composer.dispatch_external_line(&line, &self.status, outgoing_count);
                self.handle_composer_action(next, now)
            }
            ComposerAction::TogglePin(name) => Some(PaneEvent::TogglePinCommand(name)),
            ComposerAction::Handover => Some(PaneEvent::Handover),
            ComposerAction::Clear { from_editor } => Some(PaneEvent::Clear { from_editor }),
            ComposerAction::OpenContext => {
                self.panel.open_context();
                Some(PaneEvent::Redraw)
            }
            ComposerAction::OpenTasks => {
                self.panel.open_tab(crate::view::chat::Side::Tasks);
                Some(PaneEvent::Redraw)
            }
            ComposerAction::OpenGoal { text, from_editor } => Some(PaneEvent::OpenGoal { text, from_editor }),
            ComposerAction::ToggleDetails => {
                self.panel.toggle();
                Some(PaneEvent::Redraw)
            }
            ComposerAction::OpenModeMenu(anchor) => Some(PaneEvent::OpenModeMenu(anchor)),
            ComposerAction::PickMode(mode) => Some(PaneEvent::PickMode(mode)),
            ComposerAction::Compact { raw, cleanup } => {
                if self.status.revert.is_some() {
                    self.composer
                        .set_notice("An undo is staged — Redo first, or send a new prompt to commit the undo.");
                    return Some(PaneEvent::Redraw);
                }
                let record = action_record(raw.unwrap_or_else(|| "/compact".to_owned()));
                self.stage_send(StagedOpKind::Compact { record, cleanup });
                Some(PaneEvent::Redraw)
            }
            ComposerAction::Undo => {
                self.open_revert_for_latest(now);
                Some(PaneEvent::Redraw)
            }
            ComposerAction::Redo => {
                if self.status.revert_busy.is_some() {
                    self.composer.set_notice("Wait for the current undo/redo to finish.");
                } else if let Some(expected) = self.status.revert.clone() {
                    if expected.files.is_empty() {
                        self.redo(expected, false);
                    } else {
                        self.focus_revert();
                        self.revert.open_redo(expected, now);
                    }
                } else {
                    self.composer.set_notice("Nothing to redo.");
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::Stop => {
                if !self.port.send(Command::Stop) {
                    self.composer.set_notice("Could not send Stop right now — try again.");
                } else {
                    self.stop_submissions();
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::NativeAction(id) => Some(PaneEvent::NativeAction(id)),
            ComposerAction::ReviewWork => Some(PaneEvent::ReviewWork),
            ComposerAction::RetryHistory => {
                if !self.port.send(Command::RetryHistory) {
                    self.composer.set_notice(if self.native {
                        "The native agent is busy. Try again."
                    } else {
                        "OpenCode is busy. Try again."
                    });
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::StartServer => {
                if !self.port.send(Command::StartServer) {
                    self.composer.set_notice("Could not ask to start OpenCode right now — try again.");
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::ListSessions(request) => {
                if !self.port.send(Command::ListSessions { request }) {
                    let list = crate::opencode_chat::types::SessionList {
                        request,
                        rows: Err(if self.native {
                            "The native agent is busy. Try /sessions again."
                        } else {
                            "OpenCode is busy. Try /sessions again."
                        }),
                    };
                    self.composer.session_results(&self.status, &list);
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::NewSession => Some(PaneEvent::NewSession),
            ComposerAction::CheckSession(request, session) => {
                if !self.port.send(Command::CheckSession { request, session }) {
                    self.composer.set_notice("Could not verify this session. Try again.");
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::OpenTerminal => Some(PaneEvent::OpenTerminal),
            ComposerAction::OpenedModelPicker => Some(PaneEvent::NativeModelPickerOpened),
            ComposerAction::PickModel(model) => {
                if self.port.send(Command::Model(model)) {
                    self.composer.model_command_taken();
                } else {
                    let why = self.port.change_refused();
                    self.composer.model_command_refused(why.unwrap_or("Could not change model right now — try again."));
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::Workflows(on) => {
                if !self.port.send(Command::Workflows(on)) {
                    self.composer.set_notice("Could not change that right now — try again.");
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::PickAgent(agent) => {
                if !self.port.send(Command::Agent(agent)) {
                    self.composer.set_notice("Could not change agent right now — try again.");
                }
                Some(PaneEvent::Redraw)
            }
            ComposerAction::OpenPaste(paste) => {
                self.ui.open_pasted(paste.detail().to_owned(), paste.text.clone());
                Some(PaneEvent::Redraw)
            }
            ComposerAction::Copy(text) => Some(PaneEvent::Copy(text)),
            ComposerAction::Cut(text) => Some(PaneEvent::Cut(text)),
        }
    }

    fn stage_prompt(&mut self, text: PromptText, handover: bool) {
        self.stage_prompt_with_id(
            crate::opencode_chat::new_message_id(),
            text,
            handover,
            composer::DraftCleanup::FullDraft,
        );
    }

    fn stage_prompt_with_cleanup(&mut self, text: PromptText, handover: bool, cleanup: composer::DraftCleanup) {
        self.stage_prompt_with_id(crate::opencode_chat::new_message_id(), text, handover, cleanup);
    }

    fn stage_prompt_with_id(
        &mut self,
        id: String,
        mut text: PromptText,
        handover: bool,
        cleanup: composer::DraftCleanup,
    ) {
        if self.status.session.is_none() && self.planned_session.is_none() {
            self.planned_session = Some(crate::opencode_chat::new_session_id());
        }
        // The checkpoint saves this record before the send leaves. Reopened from it, the summary
        // must still go as a handover, not as a message of the user's that lifts Stop.
        text.handover |= handover;
        let record = Unsent::new(id, text);
        self.stage_send(if handover {
            StagedOpKind::Handover { record, separate: false }
        } else {
            StagedOpKind::Send { record, cleanup }
        });
    }

    fn stage_send(&mut self, kind: StagedOpKind) {
        // The checkpoint gives ownership to the staged record in the same snapshot.
        match kind.draft_cleanup() {
            composer::DraftCleanup::FullDraft => self.composer.clear_draft(),
            composer::DraftCleanup::CommandTextOnly => self.composer.clear_command_text_keep_attachments(),
            composer::DraftCleanup::Keep => {}
        }
        // An automatic summary was verified for the writing endpoint. A
        // pending picker choice cannot claim it as a new user submission.
        let pending = !matches!(kind, StagedOpKind::Handover { separate: true, .. });
        let destination = self.port.native_target(pending).map(Box::new);
        if !matches!(kind, StagedOpKind::Handover { .. }) {
            self.ui.sent();
        }
        self.pending_ops.push(StagedOp { destination, checkpoint_gen: None, stopped: false, kind });
        self.tell_submissions();
        if !self.defer_checkpoint {
            self.tag_staged_ops(0);
            let _ = self.dispatch_staged_ops(0);
        }
    }

    fn handle_ask_event(&mut self, event: Option<AskEvent>) -> Option<PaneEvent> {
        match event? {
            AskEvent::Command(cmd) => {
                if self.asks_covered() {
                    self.asks.send_failed();
                    return Some(PaneEvent::Redraw);
                }
                if !self.port.send(cmd) {
                    self.asks.send_failed();
                }
                Some(PaneEvent::Redraw)
            }
            AskEvent::Redraw => Some(PaneEvent::Redraw),
        }
    }

    fn handle_panel_event(&mut self, event: PanelEvent) -> Option<PaneEvent> {
        match event {
            PanelEvent::Detail(hit) => {
                let side = self.panel.selected(&self.status.panels);
                if let crate::view::chat::side::Activated::Stop(tool) =
                    self.panel.shared.activate(&mut self.ui, &mut self.model, 0, side, hit)
                    && let Some(request) = self.panel.stop_shell(tool, &self.model, &self.status.panels)
                {
                    let _ = self.port.send(Command::Panel(request));
                }
                Some(PaneEvent::Redraw)
            }
            PanelEvent::None => None,
            PanelEvent::Redraw => Some(PaneEvent::Redraw),
            PanelEvent::Work(action) => Some(PaneEvent::Work(action)),
            PanelEvent::ShowCall(key) => {
                if let Some(at) = self.call_of(&key) {
                    self.ui.jump_to_tool(&self.model, at);
                }
                Some(PaneEvent::Redraw)
            }
            PanelEvent::MessageChild(id) => {
                self.view_child(id, true);
                Some(PaneEvent::Redraw)
            }
            PanelEvent::WorkerJob(job, dir) => Some(PaneEvent::WorkerJob(job, dir)),
            PanelEvent::DiffComment(location) => Some(PaneEvent::DiffComment(location)),
            PanelEvent::Command(cmd) => {
                if matches!(cmd, Command::ViewChild(Some(_))) {
                    self.revert.close();
                    self.ui.focused = self.focus_before_press;
                }
                let _ = self.port.send(cmd);
                Some(PaneEvent::Redraw)
            }
        }
    }

    /// Opens a subagent's conversation; with `message`, its message box gets the keyboard.
    fn view_child(&mut self, id: String, message: bool) {
        if self.model.agent.as_ref() == Some(&id) {
            self.child_box.focused |= message;
            return;
        }
        self.revert.close();
        self.ui.focused = self.focus_before_press;
        self.message_child = message.then(|| id.clone());
        let _ = self.port.send(Command::ViewChild(Some(id)));
    }

    /// The item of the call that started a subagent or a worker job, while the tab's own
    /// conversation shows it and nothing else could be meant.
    fn call_of(&self, key: &panel::Key) -> Option<claude_switch_core::transcript::ItemId> {
        if !self.native || self.model.agent.is_some() {
            return None;
        }
        match key {
            panel::Key::Child(id) => {
                let child = self.status.panels.children.iter().find(|c| c.id == *id && !c.call.is_empty())?;
                panel::launch_call(&self.model, &child.call, Some(child.started).filter(|&at| at > 0))
            }
            panel::Key::Worker(job) => self.worker_call(job),
            _ => None,
        }
    }

    /// The call that launched a worker job from this chat, if it is loaded and the only one.
    fn worker_call(&self, job: &str) -> Option<claude_switch_core::transcript::ItemId> {
        use claude_switch_core::transcript::ItemKind;
        if !self.native || self.model.agent.is_some() || job.is_empty() {
            return None;
        }
        let run = self.status.panels.workers.iter().find(|run| run.job == job && !run.call.is_empty())?;
        // A newer call can reuse the ID of an older launch outside the
        // loaded page. Only the successful result identifies this job.
        let mut calls = self.model.items.iter().filter_map(|(&at, item)| {
            let ItemKind::Tool { id, state: claude_switch_core::transcript::ToolState::Ok, .. } = &item.kind else {
                return None;
            };
            if id != &run.call {
                return None;
            }
            let result = self.status.details.results.get(&at)?;
            crate::opencode_chat::session::worker_runs::started_jobs(&result.text)
                .iter()
                .any(|(id, _)| id == job)
                .then_some(at)
        });
        calls.next().filter(|_| calls.next().is_none())
    }

    /// What the open boxes can say of the conversation, looked up when either changed.
    fn sync_boxes(&mut self) {
        let (open, opened) = self.panel.open_boxes();
        let at = (self.model.generation, self.model.revision, opened, self.model.agent.is_some());
        if self.boxes_at == Some(at) {
            return;
        }
        let loaded = open.iter().filter(|key| self.call_of(key).is_some()).cloned().collect();
        self.boxes_at = Some(at);
        self.panel.set_loaded(loaded);
    }

    /// What the worker jobs' boxes say from their files, without the keys the session knows.
    fn mask_workers(&mut self) {
        const HEAD: usize = 1200;
        let masks = self.status.panels.work.mask_revision;
        let runs = self.status.panels.workers.iter().filter_map(|run| Some((&run.job, run.state.as_ref()?)));
        if self.worker_texts.0 == masks
            && runs.clone().count() == self.worker_texts.1.len()
            && runs
                .clone()
                .all(|(job, state)| self.worker_texts.1.get(job).is_some_and(|old| std::sync::Arc::ptr_eq(old, state)))
        {
            return;
        }
        let hide = |text: &str| self.port.mask_plan_text(text);
        let texts = runs
            .clone()
            .map(|(job, state)| {
                let last_tool = match &state.in_flight {
                    Some(now) if state.live() => Some(format!("{now} (running)")),
                    _ => state.last_tool.clone(),
                };
                // Its start is all a box shows; a key cut at the end of it is not in that.
                let reply = state.reply.as_ref().map(|r| hide(&r.chars().take(HEAD).collect::<String>()));
                (job.clone(), panel::WorkerText { reply, last_tool: last_tool.map(|t| hide(&t)) })
            })
            .collect();
        let states = runs.map(|(job, state)| (job.clone(), state.clone())).collect();
        self.worker_texts = (masks, states);
        self.panel.set_worker_texts(texts);
    }

    /// The entry of the conversation's open menu the user chose.
    fn conv_menu_chosen(&mut self, id: u32, now: Instant) -> Option<PaneEvent> {
        let work = std::mem::take(&mut self.work_choices);
        if let Some(chosen) = id.checked_sub(MENU_WORK).and_then(|i| work.into_iter().nth(i as usize)) {
            return self.open_running_work(chosen).or(Some(PaneEvent::Redraw));
        }
        if id == MENU_UNDO {
            if let Some(item_id) = self.ui.menu_item() {
                self.open_revert_for_item(item_id, now);
            }
            return Some(PaneEvent::Redraw);
        }
        if id == MENU_FORK {
            return self.fork_from_menu().or(Some(PaneEvent::Redraw));
        }
        if id == crate::view::ui::QUOTE {
            return self.quote_reply(now);
        }
        Some(self.ui.menu_text(id).map_or(PaneEvent::Redraw, PaneEvent::Copy))
    }

    /// The list of running agents and workers is open: it has the keys, the text and the pastes.
    fn work_list_open(&self) -> bool {
        self.conv_menu.is_some() && !self.work_choices.is_empty()
    }

    fn close_work_list(&mut self) {
        self.work_choices.clear();
        self.conv_menu = None;
    }

    /// Lists the running agents and workers at `at`, newest first, to choose one to open.
    fn list_running_work(&mut self, at: Rect) {
        self.close_work_list();
        self.work_from = at;
        self.fill_work_list();
    }

    /// Brings the open list up to date. What ended meanwhile stays in its place, to choose no
    /// more, so that no entry moves under the pointer because another one went.
    fn refresh_work_list(&mut self) {
        if self.work_list_open() {
            self.fill_work_list();
        }
    }

    fn fill_work_list(&mut self) {
        use crate::opencode_chat::panels::ChildState;
        let listed = |work: &RunningWork| self.work_choices.contains(work);
        let panels = &self.status.panels;
        let children = panels.children.iter().filter_map(|c| {
            let work = RunningWork::Child(c.id.clone());
            let state = match c.state {
                ChildState::Waiting => "Waiting",
                state if state.active() => "Running",
                _ if listed(&work) => "Ended",
                _ => return None,
            };
            let name = [c.name.as_str(), c.title.as_str()];
            let name = name.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            Some((c.started, name, state, work))
        });
        let workers = panels.workers.iter().filter_map(|w| {
            let work = RunningWork::Worker(w.job.clone());
            let queued = w.state.as_ref().is_some_and(|s| s.state == claude_switch_core::bridge::State::Queued);
            let state = match w.live() {
                true if queued => "Queued",
                true => "Running",
                false if listed(&work) => "Ended",
                false => return None,
            };
            let started = w.started.or_else(|| w.started_ms()).unwrap_or(0);
            Some((started, format!("Worker · {}", w.name()), state, work))
        });
        let mut work: Vec<_> = children.chain(workers).collect();
        if work.iter().all(|(_, _, state, _)| *state == "Ended") {
            return self.close_work_list();
        }
        work.sort_by_key(|(started, ..)| std::cmp::Reverse(*started));
        let items = work.iter().zip(MENU_WORK..).map(|((_, name, state, _), id)| {
            mdshared_ui::menu::Item::new(id, single_line_preview(name, 80)).hint(*state).enabled(*state != "Ended")
        });
        let items: Vec<_> = items.collect();
        let work: Vec<_> = work.into_iter().map(|(.., work)| work).collect();
        // Everything the same, or the entry that was marked still is.
        if let Some(menu) = &mut self.conv_menu
            && self.work_choices == work
        {
            menu.items = items;
            return;
        }
        let marked = self.conv_menu.as_ref().and_then(|m| self.work_choices.get(m.hover?).cloned());
        let at = self.work_from;
        let mut menu = Menu::new(items, at.x, at.bottom(), false).around(at);
        menu.set_high_contrast(self.high_contrast);
        if let Some(i) = marked.and_then(|marked| work.iter().position(|w| *w == marked)) {
            menu.highlight(i);
        }
        self.conv_menu = Some(menu);
        self.work_choices = work;
    }

    /// Opens a subagent's conversation, or shows a worker's job, as its card in the panel does.
    /// It may be gone since the list was made.
    fn open_running_work(&mut self, work: RunningWork) -> Option<PaneEvent> {
        let panels = &self.status.panels;
        let event = match work {
            RunningWork::Child(id) => {
                panels.children.iter().any(|c| c.id == id).then(|| PanelEvent::Command(Command::ViewChild(Some(id))))
            }
            RunningWork::Worker(job) => panels
                .workers
                .iter()
                .find(|w| w.job == job)
                .map(|w| PanelEvent::WorkerJob(job, w.state.as_ref().map(|s| s.dir.clone()))),
        };
        self.handle_panel_event(event?)
    }

    // All ordinary sends pass here before staging, clearing the draft or stopping a turn.
    fn hold_for_idle_offer(&mut self) -> bool {
        let Some(notice) = self.idle_notice else { return false };
        self.composer.set_notice(notice);
        true
    }

    fn confirm_send(&mut self, text: PromptText, outgoing: Option<String>, now: Instant) -> bool {
        if outgoing.is_some() && self.hold_for_idle_offer() {
            return true;
        }
        let Some(rev) = self.status.revert.clone() else { return false };
        if self.status.revert_busy.is_some() {
            self.composer.set_notice("Wait for the current undo/redo to finish before sending.");
        } else {
            self.focus_revert();
            self.revert.open_commit_send(text, &rev, outgoing, now);
        }
        true
    }

    fn handle_revert_action(&mut self, action: RevertAction) -> Option<PaneEvent> {
        match action {
            RevertAction::Unused => None,
            RevertAction::Redraw => Some(PaneEvent::Redraw),
            RevertAction::Stage { message_id, files } => {
                if !self.port.send(Command::RevertStage { message_id, files }) {
                    self.composer.set_notice("Could not start undo right now — try again.");
                } else if self.native {
                    // What it takes back must not be clicked in the meantime.
                    self.drain();
                }
                Some(PaneEvent::Redraw)
            }
            RevertAction::CommitAndSend { text, expected, outgoing } => {
                if self.status.revert.as_ref().is_none_or(|current| !current.same_boundary(&expected)) {
                    self.composer.set_notice(REVERT_CHANGED);
                    return Some(PaneEvent::Redraw);
                }
                let from_composer = outgoing.is_none();
                let matches = if let Some(id) = &outgoing {
                    self.status.outgoing.iter().any(|o| {
                        o.id == *id
                            && o.text == text
                            && matches!(o.state, SendState::Held | SendState::Uncertain | SendState::Failed(_))
                    })
                } else {
                    self.composer.picture_issue().is_none() && self.composer.prompt() == text
                };
                if !matches {
                    self.composer.set_notice("The message changed. Send again to confirm the updated draft.");
                    return Some(PaneEvent::Redraw);
                }
                if !matches!(self.status.link, LinkState::Ready { .. }) {
                    self.composer.set_notice(if self.native {
                        "The native agent is not ready — the message is still in the box."
                    } else {
                        "OpenCode is not connected — the message is still in the box."
                    });
                    return Some(PaneEvent::Redraw);
                }
                if self.status.revert_busy.is_some() {
                    self.composer.set_notice("Wait for the current undo/redo to finish before sending.");
                    return Some(PaneEvent::Redraw);
                }
                let id = outgoing.unwrap_or_else(crate::opencode_chat::new_message_id);
                self.stage_send(StagedOpKind::SendCommitRevert {
                    record: Unsent::new(id, text),
                    expected,
                    from_composer,
                });
                Some(PaneEvent::Redraw)
            }
            RevertAction::Redo { expected } => {
                self.redo(expected, true);
                Some(PaneEvent::Redraw)
            }
        }
    }

    fn open_revert_for_item(&mut self, id: claude_switch_core::transcript::ItemId, now: Instant) {
        if self.model.agent.is_some() {
            return;
        }
        if self.status.session_sync_pending {
            self.composer.set_notice(if self.native {
                "Waiting for the native agent to synchronize the session and staged undo."
            } else {
                "Waiting for OpenCode to synchronize the session and staged undo."
            });
            return;
        }
        if !matches!(self.status.link, LinkState::Ready { .. }) {
            self.composer.set_notice(if self.native {
                "Cannot undo while the native agent is not ready."
            } else {
                "Cannot undo while disconnected from OpenCode."
            });
            return;
        }
        if self.status.revert_busy.is_some() {
            self.composer.set_notice("Wait for the current undo/redo to finish.");
            return;
        }
        let found =
            self.model.items.get(&id).and_then(|item| match &item.kind {
                claude_switch_core::transcript::ItemKind::Prompt {
                    text, uuid: Some(msg_id), synthetic: false, ..
                } if !msg_id.is_empty() => Some((msg_id.clone(), text.clone())),
                _ => None,
            });
        let Some((msg_id, text)) = found else {
            self.composer.set_notice("Only a sent user message can be undone to.");
            return;
        };
        let running =
            matches!(self.status.run, RunState::Running | RunState::Stopping) || self.status.compaction.is_active();
        self.focus_revert();
        self.revert.open(msg_id, text, running, now);
    }

    fn fork_from_menu(&self) -> Option<PaneEvent> {
        let id = self.ui.menu_item()?;
        if self.conv_fork_prompt.as_deref()? != self.model.native_branch(id)? {
            return None;
        }
        self.branch_at(id)
    }

    fn branch_at(&self, id: claude_switch_core::transcript::ItemId) -> Option<PaneEvent> {
        let message = self.model.native_branch(id)?;
        if !self.native || self.painted_ids.get(&id.offset)? != message {
            return None;
        }
        let item = self.model.items.get(&id)?;
        if matches!(item.kind, claude_switch_core::transcript::ItemKind::Assistant { .. }) {
            return Some(PaneEvent::Fork { prompt: message.to_owned(), draft: DraftText::default() });
        }
        let claude_switch_core::transcript::ItemKind::Prompt {
            text,
            uuid: Some(prompt),
            pastes,
            pictures,
            synthetic: false,
            queued: false,
        } = &item.kind
        else {
            return None;
        };
        let draft = DraftText {
            prompt: PromptText {
                full: text.clone(),
                pastes: pastes.clone(),
                pictures: std::sync::Arc::new(pictures.clone()),
                unavailable: false,
                typed: None,
                handover: false,
            },
            shown: Vec::new(),
        };
        Some(PaneEvent::Fork { prompt: prompt.clone(), draft })
    }

    fn open_revert_for_latest(&mut self, now: Instant) {
        let latest = self.model.items.iter().rev().find_map(|(&id, item)| {
            matches!(
                &item.kind,
                claude_switch_core::transcript::ItemKind::Prompt { uuid: Some(m), synthetic: false, .. } if !m.is_empty()
            )
            .then_some(id)
        });
        match latest {
            Some(id) => self.open_revert_for_item(id, now),
            None => self.composer.set_notice("Nothing to undo yet."),
        }
    }

    fn activate_outgoing(&mut self, hit: OutgoingHit, now: Instant) -> PaneEvent {
        self.outgoing_delta = 0.0;
        match hit {
            OutgoingHit::Previous => {
                self.outgoing_first = self.outgoing_first.checked_sub(1).unwrap_or(self.outgoing_last_start)
            }
            OutgoingHit::Next => self.outgoing_first = (self.outgoing_first + 1) % (self.outgoing_last_start + 1),
            OutgoingHit::Resend(id) => {
                // Not past a message that is still being saved.
                if !(self.native && self.send_now_gate().on_its_way)
                    && !self.has_pending_or_staged_take_back(&id)
                    && !self.staged_sends.iter().any(|s| s.record.id == id)
                    && let Some(item) = self
                        .status
                        .outgoing
                        .iter()
                        .find(|o| o.id == id && matches!(o.state, SendState::Uncertain | SendState::Failed(_)))
                {
                    let record = Unsent::new(id.clone(), item.text.clone());
                    if self.native && self.confirm_send(record.text.clone(), Some(id.clone()), now) {
                        return PaneEvent::Redraw;
                    }
                    let operation = self.operation_token();
                    if self.port.send(Command::Resend { operation, id }) {
                        self.staged_sends.push(Submitted { operation, record });
                    } else {
                        self.composer.set_notice("Could not resend right now — try again.");
                    }
                }
            }
            OutgoingHit::MoveForeground(id) => {
                let Some(item) = self.status.outgoing.iter().find(|o| o.id == id) else { return PaneEvent::Redraw };
                if !self.native
                    || !self.status.can_move_foreground
                    || item.state != SendState::Queued
                    || self.goes_by_itself(&id).is_some()
                    || !send_now_button(&self.send_now_gate(), &self.status.run, &item.state).0
                {
                    return PaneEvent::Redraw;
                }
                if !self.port.send(Command::MoveForeground { id }) {
                    self.composer.set_notice("Could not send now. Your message is still queued.");
                }
            }
            OutgoingHit::SendNow(id) => {
                // The status may have moved on since the frame that drew it.
                let gate = self.send_now_gate();
                let Some(item) = self.status.outgoing.iter().find(|o| o.id == id) else { return PaneEvent::Redraw };
                if self.goes_by_itself(&id).is_some() || !send_now_button(&gate, &self.status.run, &item.state).0 {
                    return PaneEvent::Redraw;
                }
                let stops = item.state == SendState::Queued;
                if self.native
                    && item.state == SendState::Held
                    && self.confirm_send(item.text.clone(), Some(id.clone()), now)
                {
                    return PaneEvent::Redraw;
                }
                if self.port.send(Command::SendNow { id: id.clone() }) {
                    self.ui.sent();
                    if stops {
                        self.stop_submissions();
                    }
                    // It is disabled now: keep the keyboard on the same row.
                    if self.outgoing_focus.as_ref().is_some_and(|f| matches!(f, OutgoingHit::SendNow(_))) {
                        self.outgoing_focus = Some(OutgoingHit::TakeBack(id));
                    }
                } else {
                    self.composer.set_notice("Could not send Stop and send now right now — try again.");
                }
            }
            OutgoingHit::TakeBack(id) => {
                if let Some(o) = self.status.outgoing.iter().find(|o| o.id == id)
                    && !self.has_pending_or_staged_take_back(&id)
                {
                    let record = Unsent { id, text: o.text.clone(), cancelling: true };
                    self.pending_ops.push(StagedOp {
                        destination: None,
                        checkpoint_gen: None,
                        stopped: false,
                        kind: StagedOpKind::TakeBack(record),
                    });
                    if !self.defer_checkpoint {
                        self.tag_staged_ops(0);
                        let _ = self.dispatch_staged_ops(0);
                    } else if let Some(op) = self.pending_ops.last() {
                        self.port.hold_back(&op.unsent().id);
                    }
                }
            }
            OutgoingHit::DiscardDraft(id) => {
                if self.status.outgoing.iter().any(|o| o.id == id && o.state == SendState::Draft) {
                    if !self.port.send(Command::DiscardDraft { id }) {
                        self.composer.set_notice("Could not discard the draft. Try again.");
                    } else if self.native {
                        self.drain();
                        return PaneEvent::Checkpoint;
                    }
                }
            }
        }
        PaneEvent::Redraw
    }

    fn holds_messages(&self) -> bool {
        self.status.outgoing.iter().any(|o| o.state == SendState::Held)
    }

    /// The composer's word that a message was not sent goes with the last held message.
    fn settle_target_notice(&mut self) {
        if !self.holds_messages() {
            self.composer.drop_notice(crate::native_chat::TARGET_CHANGED);
        }
    }

    /// What the message waits for, if it goes by itself: its row offers no Send now then.
    fn goes_by_itself(&self, id: &str) -> Option<&'static str> {
        if self.status.native_sends_waiting.iter().any(|waiting| waiting == id) {
            return Some(NATIVE_SWITCH_NOTE);
        }
        self.status.native_line.iter().find(|(waiting, _)| waiting == id).map(|(_, why)| *why)
    }

    /// What every Send now shares: the link, one already going, a question to answer first (a
    /// stopped step would cancel it), a Take back still open (OpenCode resumes its whole inbox),
    /// and a message on its way (it starts the turn itself). The core checks the same.
    fn send_now_gate(&self) -> SendNowGate {
        use crate::opencode_chat::session::send_now::{ASKS_WAIT, TAKE_BACK_WAIT};
        let taking_back = !self.staged_take_backs.is_empty()
            || self.pending_ops.iter().any(|op| matches!(op.kind, StagedOpKind::TakeBack(_)))
            || self.status.outgoing.iter().any(|o| o.state.is_cancelling());
        let wait = if !self.status.asks.is_empty() {
            Some(ASKS_WAIT)
        } else if taking_back {
            Some(TAKE_BACK_WAIT)
        } else {
            None
        };
        SendNowGate {
            native: self.native,
            ready: matches!(self.status.link, LinkState::Ready { .. }) && !self.status.sending_now,
            wait,
            on_its_way: !self.staged_sends.is_empty()
                || self.pending_ops.iter().any(|op| !matches!(op.kind, StagedOpKind::TakeBack(_)))
                || self.status.outgoing.iter().any(|o| o.state == SendState::Sending),
        }
    }

    /// The tooltip anchor of a drawn button, enabled or not.
    fn tip_under(&self, x: f32, y: f32) -> Option<Over<usize>> {
        let key = self.outgoing_tips.iter().rposition(|(r, _)| r.contains(x, y))?;
        let (anchor, text) = self.outgoing_tips[key];
        Some(Over { key, text: text.to_owned(), anchor })
    }

    fn hit_outgoing(&self, x: f32, y: f32) -> Option<OutgoingHit> {
        self.outgoing_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone())
    }

    fn hit_find(&self, x: f32, y: f32) -> Option<FindControl> {
        self.find_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, c)| *c)
    }

    fn hit_welcome(&self, x: f32, y: f32) -> Option<usize> {
        self.welcome_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i)
    }

    fn draw_welcome_starts(&mut self, p: &mut Painter, pal: &Palette, row: Rect, popup: bool) {
        let has_command = |name: &str| {
            self.status.client_commands.is_some_and(|list| list.iter().any(|c| c.eq_ignore_ascii_case(name)))
                || self.status.commands.iter().any(|c| c.name.eq_ignore_ascii_case(name))
        };
        let defaults: Vec<&str> = ["init", "review", "sessions", "compact", "context"]
            .into_iter()
            .filter(|name| has_command(name))
            .take(3)
            .collect();
        let mut starts: Vec<(String, WelcomeStart)> =
            crate::view::chat::welcome::select_command_starts(&self.composer.native_prefs.pins, &defaults, has_command)
                .into_iter()
                .map(|name| (format!("/{name}"), WelcomeStart::Command(name)))
                .collect();
        starts.push(("Paste a picture".into(), WelcomeStart::Paste));
        let indexed: Vec<(String, usize)> =
            starts.iter().enumerate().map(|(i, (label, _))| (label.clone(), i)).collect();
        let hover = if popup { None } else { self.welcome_hover };
        crate::view::chat::welcome::draw_start_pills(p, pal, row, &indexed, hover, &mut self.welcome_hits);
        self.welcome_starts = starts;
    }

    pub fn cursor(&self, x: f32, y: f32) -> Cursor {
        if self.side_question.rect.contains(x, y) && !self.popup_open() {
            return self.side_question.cursor(x, y);
        }
        if self.ui.overlay_open() {
            return self.ui.pointer_cursor(x, y).unwrap_or(Cursor::Default);
        }
        if self.panel.overlay_open()
            && let Some(c) = self.panel.cursor(x, y)
        {
            return c;
        }
        if self.conv_menu.is_some() || self.find_input.menu_open() || self.asks.menu_open() {
            return Cursor::Default;
        }
        if let Some(c) = self.revert.cursor(x, y) {
            return c;
        }
        if let Some(c) = self.asks.cursor_at(x, y) {
            return c;
        }
        if let Some(c) = self.plan.cursor((x, y)) {
            return c;
        }
        if let Some(c) = self.child_box.cursor(x, y) {
            return c;
        }
        if let Some(c) = self.composer.cursor(x, y) {
            return c;
        }
        if let Some(c) = self.panel.cursor(x, y) {
            return c;
        }
        if let Some(ctrl) = self.hit_find(x, y) {
            return match ctrl {
                FindControl::Text => Cursor::Text,
                FindControl::Field => Cursor::Default,
                _ => Cursor::Hand,
            };
        }
        if self.hit_outgoing(x, y).is_some() || self.hit_welcome(x, y).is_some() {
            return Cursor::Hand;
        }
        if let Some(c) = self.ui.pointer_cursor(x, y) {
            return c;
        }
        Cursor::Default
    }

    pub fn pointer_move(&mut self, x: f32, y: f32, now: Instant) -> Option<PaneEvent> {
        let ev = self.pointer_move_inner(x, y, now);
        // Over a popup or the side panel's overlay the buttons below show no tip.
        let covered = self.ui.overlay_open()
            || self.panel.overlay_open()
            || self.conv_menu.is_some()
            || self.plan.field().menu_open()
            || self.child_box.input.menu_open()
            || self.find_input.menu_open()
            || self.asks.menu_open()
            || self.composer.popup_open()
            || self.side_question.rect.contains(x, y);
        let over = if covered { None } else { self.tip_under(x, y) };
        let tip = self.tip.hover_at(now, over, (x, y));
        ev.or(tip.then_some(PaneEvent::Redraw))
    }

    fn pointer_move_inner(&mut self, x: f32, y: f32, now: Instant) -> Option<PaneEvent> {
        self.release_covered_ask();
        self.mouse = (x, y);
        if self.side_question.rect.contains(x, y) && !self.popup_open() {
            return None;
        }
        if self.ui.overlay_open() {
            return self.ui.moved(x, y).then_some(PaneEvent::Redraw);
        }
        if self.panel.overlay_open() {
            let ev = self.panel.pointer_move(x, y);
            return self.handle_panel_event(ev);
        }
        if let Some(menu) = &mut self.conv_menu {
            return menu.pointer(x, y).then_some(PaneEvent::Redraw);
        }
        if self.plan.pointer((x, y), now) {
            return Some(PaneEvent::Redraw);
        }
        if self.child_box.input.menu_open() || self.child_box.input.is_dragging() {
            let b = &mut self.child_box;
            let area = b.area();
            let o = with_gfx(|gfx| b.input.pointer_move(&mut b.field, gfx, area, (x, y), now));
            return o.redraw().then_some(PaneEvent::Redraw);
        }
        if (self.find_input.menu_open() || self.find_input.is_dragging()) && self.find_field_rect.w > 0.0 {
            let area = self.find_field_area();
            if let Some(find) = self.ui.find_mut() {
                let o = with_gfx(|gfx| self.find_input.pointer_move(&mut find.field, gfx, area, (x, y), now));
                if o.taken() {
                    return o.redraw().then_some(PaneEvent::Redraw);
                }
            }
        }
        if self.asks.menu_open() {
            let ev = self.asks.pointer_move(x, y, now);
            return self.handle_ask_event(ev);
        }
        if self.composer.popup_open() {
            let act = self.composer.pointer_move(x, y, now);
            return self.handle_composer_action(act, now);
        }

        let mut redraw = false;
        let prev_find = self.find_hover;
        self.find_hover = self.hit_find(x, y);
        if self.find_hover != prev_find {
            redraw = true;
        }
        let prev_out = self.outgoing_hover.clone();
        self.outgoing_hover = self.hit_outgoing(x, y);
        if self.outgoing_hover != prev_out {
            redraw = true;
        }
        let prev_welcome = self.welcome_hover;
        self.welcome_hover = self.hit_welcome(x, y);
        if self.welcome_hover != prev_welcome {
            redraw = true;
        }

        if self.layout.revert.h > 0.0 {
            let rev = self.revert.pointer_move(x, y);
            if !matches!(rev, RevertAction::Unused) {
                redraw = true;
            }
            if self.revert.contains(x, y) {
                return redraw.then_some(PaneEvent::Redraw);
            }
        }

        if !self.asks_covered()
            && self.layout.asks.h > 0.0
            && let Some(ev) = self.asks.pointer_move(x, y, now)
        {
            let handled = self.handle_ask_event(Some(ev));
            if self.layout.asks.contains(x, y) {
                return handled;
            }
            redraw |= handled.is_some();
        }

        let comp = self.composer.pointer_move(x, y, now);
        if comp.taken() {
            let ev = self.handle_composer_action(comp, now);
            return ev.or(redraw.then_some(PaneEvent::Redraw));
        }

        let panel_ev = self.panel.pointer_move(x, y);
        if panel_ev != PanelEvent::None {
            return self.handle_panel_event(panel_ev).or(redraw.then_some(PaneEvent::Redraw));
        }

        if self.ui.moved(x, y) {
            redraw = true;
        }
        redraw.then_some(PaneEvent::Redraw)
    }

    pub fn pointer_press(
        &mut self,
        x: f32,
        y: f32,
        button: Button,
        clicks: u32,
        mods: Mods,
        now: Instant,
    ) -> Option<PaneEvent> {
        let had_preedit = self.has_preedit();
        self.tip.press(self.tip_under(x, y).map(|o| o.key));
        let ev = self.pointer_press_inner(x, y, button, clicks, mods, now);
        self.sync_ime_surface(had_preedit);
        ev
    }

    fn pointer_press_inner(
        &mut self,
        x: f32,
        y: f32,
        button: Button,
        clicks: u32,
        mods: Mods,
        now: Instant,
    ) -> Option<PaneEvent> {
        self.release_covered_ask();
        self.outgoing_focus = None;
        self.mouse = (x, y);
        if self.side_question.rect.contains(x, y) && !self.popup_open() {
            if button == Button::Left {
                self.side_question.press(x, y);
            }
            return Some(PaneEvent::Redraw);
        }
        if self.ui.overlay_open() {
            if button == Button::Left {
                self.ui.press(x, y, clicks, mods, &mut self.model);
            }
            return Some(PaneEvent::Redraw);
        }
        // 0. Panel modal overlays (diff viewer).
        if self.panel.overlay_open() {
            let ev = self.panel.pointer_press(x, y, button, clicks, mods).unwrap_or(PanelEvent::Redraw);
            return self.handle_panel_event(ev);
        }
        // 1. Conversation context menu.
        if let Some(mut menu) = self.conv_menu.take() {
            if button == Button::Left && menu.contains(x, y) {
                menu.pointer(x, y);
                if let Some(id) = menu.chosen() {
                    return self.conv_menu_chosen(id, now);
                }
            }
            self.work_choices.clear();
            return Some(PaneEvent::Redraw);
        }

        if self.child_box.input.menu_open() {
            self.child_box.press((x, y), button, mods, now);
            return Some(PaneEvent::Redraw);
        }
        // Let the field track successive presses for word and line selection.
        if self.child_box.cursor(x, y) != Some(Cursor::Text) {
            self.child_box.cancel();
        }
        self.child_box.focused = false;
        // 2. Find bar edit menu or find bar controls.
        if self.find_input.menu_open() {
            let area = self.find_field_area();
            if let Some(find) = self.ui.find_mut() {
                let o = match button {
                    Button::Left => {
                        with_gfx(|gfx| self.find_input.press(&mut find.field, gfx, area, (x, y), mods, now))
                    }
                    Button::Right => {
                        with_gfx(|gfx| self.find_input.secondary_press(&mut find.field, gfx, area, (x, y), now))
                    }
                    _ => self.find_input.other_press((x, y)),
                };
                if o == FieldOutcome::Edited {
                    self.ui.find_edited(now);
                }
                return Some(PaneEvent::Redraw);
            }
        }

        // 3. Open ask-card field edit menu takes every press first (and dismisses on outside click).
        if self.asks.menu_open() {
            let ev = self.asks.pointer_press(x, y, button, mods, now);
            return self.handle_ask_event(ev).or(Some(PaneEvent::Redraw));
        }

        // 4. Composer popups (model/agent picker or editor context menu).
        if self.composer.popup_open() {
            let act = self.composer.pointer_press((x, y), button, mods, now, &self.status);
            return self.handle_composer_action(act, now);
        }

        if self.plan.press((x, y), button, mods, now) {
            self.ui.blur();
            self.ui.pointer_lost();
            self.asks.clear_focus();
            if let Some(find) = self.ui.find_mut() {
                find.focused = false;
            }
            return Some(PaneEvent::Redraw);
        }
        // 5. Find bar.
        if let Some(ctrl) = self.hit_find(x, y) {
            self.revert.close();
            self.ui.pointer_lost();
            self.asks.clear_focus();
            if let Some(find) = self.ui.find_mut() {
                find.focused = true;
            }
            if ctrl == FindControl::Text {
                let area = self.find_field_area();
                if let Some(find) = self.ui.find_mut() {
                    let o = match button {
                        Button::Left => {
                            with_gfx(|gfx| self.find_input.press(&mut find.field, gfx, area, (x, y), mods, now))
                        }
                        Button::Right => {
                            with_gfx(|gfx| self.find_input.secondary_press(&mut find.field, gfx, area, (x, y), now))
                        }
                        _ => FieldOutcome::Unused,
                    };
                    if o == FieldOutcome::Edited {
                        self.ui.find_edited(now);
                    }
                }
                return Some(PaneEvent::Redraw);
            }
            if button == Button::Left && ctrl != FindControl::Field {
                self.find_pressed = Some(ctrl);
            }
            return Some(PaneEvent::Redraw);
        }

        // Press elsewhere blurs find bar (keeps it open, matching Claude's Chat).
        self.blur_find();

        self.focus_before_press = self.ui.focused;
        // The rail and chip are painted above the cards.
        if let Some(ev) = self.panel.pointer_press(x, y, button, clicks, mods) {
            self.asks.clear_focus();
            self.ui.pointer_lost();
            return self.handle_panel_event(ev);
        }

        // 5b. Undo confirmation card.
        if self.revert.is_open() {
            if self.revert.contains(x, y) {
                let act = self.revert.pointer_press(x, y, button, now);
                return self.handle_revert_action(act).or(Some(PaneEvent::Redraw));
            }
            self.revert.close();
            return Some(PaneEvent::Redraw);
        }

        // 6. Ask cards. Use the last painted position, even if the next
        // frame is late and the card's own safety delay has elapsed.
        if self.asks_covered() && self.layout.asks.contains(x, y) {
            return Some(PaneEvent::Redraw);
        }
        if self.layout.asks.h > 0.0 && self.layout.asks.contains(x, y) {
            self.ui.pointer_lost();
            let ev = self.asks.pointer_press(x, y, button, mods, now);
            return self.handle_ask_event(ev).or(Some(PaneEvent::Redraw));
        }
        // Pressing outside an ask card releases card keyboard focus so the box or conversation owns it.
        if !self.asks.is_empty() && self.asks.has_focus() {
            self.asks.pointer_press(x, y, button, mods, now);
        }

        if self.child_box.press((x, y), button, mods, now) {
            self.ui.blur();
            self.ui.pointer_lost();
            self.asks.clear_focus();
            return Some(PaneEvent::Redraw);
        }
        // 6. Outgoing message buttons.
        if button == Button::Left
            && let Some(hit) = self.hit_outgoing(x, y)
        {
            self.outgoing_pressed = Some(hit);
            return Some(PaneEvent::Redraw);
        }
        if button == Button::Left
            && let Some(idx) = self.hit_welcome(x, y)
        {
            self.welcome_pressed = Some(idx);
            return Some(PaneEvent::Redraw);
        }

        // 7. Composer box.
        if self.model.agent.is_none() && self.composer.contains(x, y) {
            if button == Button::Left && self.composer.layout.editor.contains(x, y) {
                self.ui.blur();
            } else {
                self.ui.pointer_lost();
            }
            let act = self.composer.pointer_press((x, y), button, mods, now, &self.status);
            return self.handle_composer_action(act, now);
        }

        // 8. Conversation area.
        if self.layout.conv.contains(x, y) {
            if button == Button::Right {
                let quote = self.takes_quote();
                if let Some(mut items) = self.ui.context_menu(x, y, quote) {
                    self.conv_fork_prompt = None;
                    self.work_choices.clear();
                    let current_prompt =
                        self.ui.menu_item().and_then(|id| self.model.items.get(&id)).and_then(|item| {
                            match &item.kind {
                                claude_switch_core::transcript::ItemKind::Prompt {
                                    uuid: Some(id),
                                    synthetic: false,
                                    queued: false,
                                    ..
                                } if !id.is_empty() => Some(id),
                                _ => None,
                            }
                        });
                    if current_prompt.is_some() && self.model.agent.is_none() {
                        items.push(mdshared_ui::menu::Item::new(MENU_UNDO, "Rewind").sep());
                    }
                    if self.native
                        && let Some(message) = self.ui.menu_item().and_then(|id| self.model.native_branch(id))
                    {
                        self.conv_fork_prompt = Some(message.to_owned());
                        items.push(mdshared_ui::menu::Item::new(MENU_FORK, "Branch"));
                    }
                    let mut menu = Menu::new(items, x, y, false);
                    menu.set_high_contrast(self.high_contrast);
                    self.conv_menu = Some(menu);
                    return Some(PaneEvent::Redraw);
                }
                return None;
            }
            if button == Button::Left {
                self.ui.press(x, y, clicks, mods, &mut self.model);
                return Some(PaneEvent::Redraw);
            }
        }
        None
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, mods: Mods, now: Instant) -> Option<PaneEvent> {
        let had_preedit = self.has_preedit();
        let ev = self.pointer_release_inner(x, y, button, mods, now);
        self.sync_ime_surface(had_preedit);
        ev
    }

    fn pointer_release_inner(&mut self, x: f32, y: f32, button: Button, mods: Mods, now: Instant) -> Option<PaneEvent> {
        self.release_covered_ask();
        self.mouse = (x, y);
        if button == Button::Left
            && let Some(event) = self.side_question.release(x, y)
        {
            return Some(event);
        }
        if self.ui.overlay_open() {
            if button == Button::Left {
                self.ui.release(x, y, mods, &mut self.model);
            }
            return Some(PaneEvent::Redraw);
        }
        if let Some(ev) = self.panel.pointer_release(x, y, button, &self.status.panels) {
            return self.handle_panel_event(ev);
        }
        if button == Button::Left
            && let Some(event) = self.plan.release((x, y), now, &self.status, self.port.as_ref())
        {
            return Some(event);
        }
        if button == Button::Left && self.child_box.release((x, y), now, &self.status, self.port.as_ref()) {
            return Some(PaneEvent::Redraw);
        }
        if self.find_input.is_dragging() {
            let area = self.find_field_area();
            if let Some(find) = self.ui.find_mut() {
                let o = with_gfx(|gfx| self.find_input.release(&mut find.field, gfx, area, (x, y), now));
                if o.taken() {
                    return o.redraw().then_some(PaneEvent::Redraw);
                }
            }
        }
        if button == Button::Left
            && let Some(ctrl) = self.find_pressed.take()
        {
            if self.hit_find(x, y) == Some(ctrl) {
                self.apply_find_control(ctrl, now);
            }
            return Some(PaneEvent::Redraw);
        }
        if button == Button::Left
            && let Some(hit) = self.outgoing_pressed.take()
        {
            if self.hit_outgoing(x, y).as_ref() == Some(&hit) {
                return Some(self.activate_outgoing(hit, now));
            }
            return Some(PaneEvent::Redraw);
        }
        if button == Button::Left
            && let Some(idx) = self.welcome_pressed.take()
        {
            if self.hit_welcome(x, y) == Some(idx)
                && let Some((_, start)) = self.welcome_starts.get(idx).cloned()
            {
                let act = match start {
                    WelcomeStart::Command(name) => self.composer.fill_starter_command(self.model.generation, &name),
                    WelcomeStart::Paste => self.composer.paste_picture(true),
                };
                return self.handle_composer_action(act, now).or(Some(PaneEvent::Redraw));
            }
            return Some(PaneEvent::Redraw);
        }

        if self.revert.is_open() {
            let act = self.revert.pointer_release(x, y, button, now);
            if !matches!(act, RevertAction::Unused) {
                return self.handle_revert_action(act);
            }
        }

        let outgoing_count = self.outgoing_count();
        let comp = self.composer.pointer_release(x, y, button, now, &self.status, outgoing_count, &self.model);
        if comp.taken() {
            return self.handle_composer_action(comp, now);
        }

        if !self.asks_covered()
            && self.layout.asks.h > 0.0
            && let Some(ev) = self.asks.pointer_release(x, y, button, now)
        {
            return self.handle_ask_event(Some(ev));
        }

        if button == Button::Left && self.ui.has_press() {
            let rel = self.ui.release(x, y, mods, &mut self.model);
            self.flush_earlier();
            return match rel {
                ui::Release::Copy(text) => Some(PaneEvent::Copy(text)),
                ui::Release::OpenLink(url) => Some(PaneEvent::OpenLink(url)),
                ui::Release::Branch(item_id) => self.branch_at(item_id).or(Some(PaneEvent::Redraw)),
                ui::Release::Rewind(item_id) => {
                    self.open_revert_for_item(item_id, now);
                    Some(PaneEvent::Redraw)
                }
                ui::Release::Shell(id) => {
                    self.panel.open_tab(crate::view::chat::Side::Shells);
                    self.panel.shared.select_shell(id, self.model.generation);
                    Some(PaneEvent::Redraw)
                }
                ui::Release::ShellList => {
                    self.panel.open_tab(crate::view::chat::Side::Shells);
                    Some(PaneEvent::Redraw)
                }
                ui::Release::ViewChild(id) => self.handle_panel_event(PanelEvent::Command(Command::ViewChild(id))),
                ui::Release::RunningWork(at) => {
                    self.list_running_work(at);
                    Some(PaneEvent::Redraw)
                }
                ui::Release::Miss => None,
                _ => Some(PaneEvent::Redraw),
            };
        }
        None
    }

    #[cfg(test)]
    pub fn wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32, now: Instant) -> Option<PaneEvent> {
        self.wheel_input(x, y, dx, dy, now, true)
    }

    fn wheel_input(&mut self, x: f32, y: f32, dx: f32, dy: f32, now: Instant, precise: bool) -> Option<PaneEvent> {
        self.release_covered_ask();
        self.tip.hide();
        if self.side_question.rect.contains(x, y) && !self.popup_open() {
            self.side_question.scroll(dy);
            return Some(PaneEvent::Redraw);
        }
        if self.ui.overlay_open() {
            return Some(PaneEvent::Redraw);
        }
        if self.panel.overlay_open() {
            let ev = self.panel.wheel(x, y, dy).unwrap_or(PanelEvent::Redraw);
            return self.handle_panel_event(ev);
        }
        // Open menus and pickers may lie over the side panel, so it comes after them.
        if let Some(menu) = &mut self.conv_menu {
            return menu.scroll_by(-dy).then_some(PaneEvent::Redraw);
        }
        if (self.plan.field().menu_open() || !self.popup_open()) && self.plan.wheel((x, y), (dx, dy)) {
            return Some(PaneEvent::Redraw);
        }
        if self.child_box.input.menu_open() {
            return self.child_box.input.wheel((x, y), dy).redraw().then_some(PaneEvent::Redraw);
        }
        if self.find_input.menu_open() {
            let o = self.find_input.wheel((x, y), dy);
            return o.redraw().then_some(PaneEvent::Redraw);
        }
        if self.asks.menu_open() {
            let ev = self.asks.wheel(x, y, dy);
            return self.handle_ask_event(ev);
        }
        let comp = self.composer.wheel(x, y, dx, dy, &self.status, &self.model);
        if comp.taken() {
            return self.handle_composer_action(comp, now);
        }
        if let Some(ev) = self.panel.wheel(x, y, dy) {
            return self.handle_panel_event(ev);
        }
        if !self.asks_covered() && self.layout.asks.h > 0.0 && self.layout.asks.contains(x, y) {
            let ev = self.asks.wheel(x, y, dy);
            return self.handle_ask_event(ev);
        }
        if self.layout.outgoing.contains(x, y) {
            if self.outgoing_last_start == 0 {
                return None;
            }
            self.outgoing_delta -= dy;
            if self.outgoing_delta.abs() < STRIP_H {
                return None;
            }
            let first = self.outgoing_first;
            self.outgoing_first =
                first.saturating_add_signed((self.outgoing_delta / STRIP_H) as isize).min(self.outgoing_last_start);
            self.outgoing_delta %= STRIP_H;
            if first != self.outgoing_first {
                self.outgoing_focus = None;
                return Some(PaneEvent::Redraw);
            }
            return None;
        }
        if self.layout.conv.contains(x, y) {
            return self.ui.wheel_input(x, y, dy, precise).then_some(PaneEvent::Redraw);
        }
        None
    }

    pub fn key(
        &mut self,
        name: Option<&KeyName>,
        mods: Mods,
        text: Option<&str>,
        repeat: bool,
        now: Instant,
    ) -> Option<PaneEvent> {
        let had_preedit = self.has_preedit();
        self.tip.hide();
        let ev = self.key_inner(name, mods, text, repeat, now);
        self.sync_ime_surface(had_preedit);
        ev
    }

    fn key_inner(
        &mut self,
        name: Option<&KeyName>,
        mods: Mods,
        text: Option<&str>,
        repeat: bool,
        now: Instant,
    ) -> Option<PaneEvent> {
        self.release_covered_ask();
        if self.side_question.open && name == Some(&KeyName::Escape) && !self.popup_open() {
            self.side_question.dismiss();
            return Some(PaneEvent::Redraw);
        }
        if self.ui.overlay_open() {
            if let Some(name) = name {
                self.ui.key(name, mods);
            }
            return Some(PaneEvent::Redraw);
        }
        // Temporary controls take keys first without changing the underlying
        // transcript/editor focus.
        if self.model.agent.is_some() && !self.child_box.focused {
            self.ui.focused = true;
        }
        // 0. Panel modal overlays (Esc/arrows/Refresh).
        if let Some(ev) = self.panel.key(name, mods, &self.status.panels) {
            return self.handle_panel_event(ev);
        }

        // 1. Conversation context menu.
        if let Some(mut menu) = self.conv_menu.take() {
            if let Some(name) = name {
                match name {
                    KeyName::Escape => {
                        self.work_choices.clear();
                        return Some(PaneEvent::Redraw);
                    }
                    KeyName::Up => {
                        menu.step(false);
                        self.conv_menu = Some(menu);
                        return Some(PaneEvent::Redraw);
                    }
                    KeyName::Down => {
                        menu.step(true);
                        self.conv_menu = Some(menu);
                        return Some(PaneEvent::Redraw);
                    }
                    KeyName::Enter | KeyName::Space => {
                        if let Some(id) = menu.chosen() {
                            return self.conv_menu_chosen(id, now);
                        }
                        return Some(PaneEvent::Redraw);
                    }
                    _ => {}
                }
            }
            self.conv_menu = Some(menu);
            return Some(PaneEvent::Redraw);
        }

        if self.plan.field().menu_open() {
            self.plan.key(name, mods, text, repeat);
            return Some(PaneEvent::Redraw);
        }
        if self.child_box.input.menu_open() {
            self.child_box.key(name, mods, text, repeat, &self.status, self.port.as_ref());
            return Some(PaneEvent::Redraw);
        }
        // 2. Composer popup (model/agent picker, slash menu, history search, or editor context menu).
        if self.composer.popup_open() {
            let outgoing_count = self.outgoing_count();
            let act = self.composer.key(name, mods, text, repeat, &self.status, outgoing_count, &self.model);
            self.flush_earlier();
            return self.handle_composer_action(act, now);
        }

        // 3. Ctrl+Shift+F opens/focuses Find in conversation.
        if let Some(name) = name
            && crate::termkeys::is_find(name, mods)
            && !self.is_welcome()
        {
            self.revert.close();
            self.asks.clear_focus();
            self.outgoing_focus = None;
            self.ui.find_open();
            self.ui.pointer_lost();
            return Some(PaneEvent::Redraw);
        }

        // 4. Find bar when focused.
        if self.find_focused() {
            return self.find_key(name, mods, text, now);
        }

        // Tab cycles composer -> outgoing controls -> card -> composer.
        let tab = name == Some(&KeyName::Tab) && !mods.ctrl && !mods.alt;
        if let Some(hit) = self.outgoing_focus.clone() {
            if tab {
                let index = self.outgoing_hits.iter().position(|(_, h)| *h == hit)?;
                let next = index.wrapping_add_signed(if mods.shift { -1 } else { 1 });
                self.outgoing_focus = self.outgoing_hits.get(next).map(|(_, h)| h.clone());
                if self.outgoing_focus.is_none() && !mods.shift && !self.asks_covered() {
                    self.asks.enter_focus(true);
                }
            } else if name == Some(&KeyName::Escape) {
                self.outgoing_focus = None;
            } else if matches!(name, Some(KeyName::Enter | KeyName::Space)) && mods.none() && !repeat {
                return Some(self.activate_outgoing(hit, now));
            }
            return Some(PaneEvent::Redraw);
        }
        // 5. Ask cards ONLY when the card itself has keyboard focus (user moved to it with Tab/Up
        // or clicked it). Keys typed while the message box has focus must never answer or reject a card.
        if self.asks.has_focus() {
            let kp = KeyPress { name: name.cloned(), mods, text: text.map(str::to_owned), repeat };
            let ev = self.asks.key(&kp, now);
            if tab && mods.shift && !self.asks.has_focus() {
                self.outgoing_focus = self.outgoing_hits.last().map(|(_, h)| h.clone());
            }
            return self.handle_ask_event(ev);
        }

        if self.revert_owns_keys() {
            if let Some(name) = name {
                let act = self.revert.key(name, mods, repeat, now);
                return self.handle_revert_action(act);
            }
            return Some(PaneEvent::Redraw);
        }

        if name == Some(&KeyName::F(7)) && mods.none() && self.status.native_plan.is_some() && self.plan.enter_editor()
        {
            self.ui.blur();
            self.ui.pointer_lost();
            return Some(PaneEvent::Redraw);
        }
        if self.plan.focused {
            let key = KeyPress { name: name.cloned(), mods, text: text.map(str::to_owned), repeat };
            return self.plan.focused_key(&key, &self.status, self.port.as_ref());
        }

        let takes_next_prompt = tab
            && !mods.shift
            && self.model.agent.is_none()
            && self.composer.visible_next_prompt(&self.status).is_some();
        if tab && !takes_next_prompt && (!mods.shift || self.asks.is_empty()) && !self.outgoing_hits.is_empty() {
            self.outgoing_focus =
                if mods.shift { self.outgoing_hits.last() } else { self.outgoing_hits.first() }.map(|(_, h)| h.clone());
            self.ui.pointer_lost();
            return Some(PaneEvent::Redraw);
        }
        // Tab/Shift+Tab (or Up in an empty box) moves keyboard focus from the message box to the card.
        // Not Up in a native tab: there it recalls the last prompt, and the next keys must not answer
        // a card the user did not go to.
        if !self.asks_covered()
            && !self.asks.is_empty()
            && let Some(name) = name
        {
            if *name == KeyName::Tab
                && !mods.ctrl
                && !mods.alt
                && !takes_next_prompt
                && self.asks.enter_focus(!mods.shift)
            {
                self.ui.pointer_lost();
                return Some(PaneEvent::Redraw);
            }
            if *name == KeyName::Up
                && !self.native
                && mods.none()
                && !self.ui.focused
                && self.composer.text().is_empty()
                && self.asks.enter_focus(false)
            {
                return Some(PaneEvent::Redraw);
            }
        }

        if self.child_box.focused && name != Some(&KeyName::Escape) {
            self.child_box.key(name, mods, text, repeat, &self.status, self.port.as_ref());
            return Some(PaneEvent::Redraw);
        }
        // 6. The editor consumes navigation even when its caret cannot move.
        if let Some(name) = name {
            if self.ui.focused
                && matches!(name, KeyName::PageUp | KeyName::PageDown | KeyName::Home | KeyName::End)
                && self.ui.key(name, mods)
            {
                return Some(PaneEvent::Redraw);
            }
            if matches!(name, KeyName::Char('c' | 'C'))
                && mods.ctrl
                && !mods.alt
                && (!mods.shift || self.native)
                && (self.model.agent.is_some() || !self.composer.has_selection())
                && let Some(sel) = self.ui.selected_text()
            {
                return Some(PaneEvent::Copy(sel));
            }
            if self.ui.focused
                && matches!(name, KeyName::Char('a' | 'A'))
                && mods.ctrl
                && !mods.alt
                && !mods.shift
                && self.ui.select_all()
            {
                return Some(PaneEvent::Redraw);
            }
            if *name == KeyName::Escape && mods.none() && self.ui.has_selection() && self.ui.key(name, mods) {
                return Some(PaneEvent::Redraw);
            }
        }

        if self.model.agent.is_some() {
            if let Some(k) = name
                && !self.ui.key(k, mods)
                && *k == KeyName::Escape
                && mods.none()
            {
                return self.handle_panel_event(PanelEvent::Command(Command::ViewChild(None)));
            }
            return Some(PaneEvent::Redraw);
        }
        // 7. Composer editor.
        let outgoing_count = self.outgoing_count();
        let act = self.composer.key(name, mods, text, repeat, &self.status, outgoing_count, &self.model);
        self.flush_earlier();
        if act.taken() {
            return self.handle_composer_action(act, now);
        }

        // 8. Fallback to Ui (e.g. Escape closing overlay/markdown).
        if let Some(name) = name
            && self.ui.key(name, mods)
        {
            return Some(PaneEvent::Redraw);
        }
        None
    }

    pub fn menu_key(&mut self, now: Instant) -> Option<PaneEvent> {
        let had_preedit = self.has_preedit();
        let ev = self.menu_key_inner(now);
        self.sync_ime_surface(had_preedit);
        ev
    }

    fn menu_key_inner(&mut self, now: Instant) -> Option<PaneEvent> {
        self.release_covered_ask();
        if self.outgoing_focus.is_some() {
            return None;
        }
        if self.revert_owns_keys() || self.work_list_open() {
            return Some(PaneEvent::Redraw);
        }
        if self.find_focused() {
            let shift = Mods { shift: true, ..Mods::default() };
            return self.find_key(Some(&KeyName::F(10)), shift, None, now);
        }
        if self.asks.has_focus() {
            let kp = KeyPress {
                name: Some(KeyName::F(10)),
                mods: Mods { shift: true, ..Mods::default() },
                text: None,
                repeat: false,
            };
            let ev = self.asks.key(&kp, now);
            return self.handle_ask_event(ev);
        }
        if self.plan.focused {
            self.plan.key(Some(&KeyName::F(10)), Mods { shift: true, ..Default::default() }, None, false);
            return Some(PaneEvent::Redraw);
        }
        if self.child_box.focused {
            self.child_box.key(
                Some(&KeyName::F(10)),
                Mods { shift: true, ..Default::default() },
                None,
                false,
                &self.status,
                self.port.as_ref(),
            );
            return Some(PaneEvent::Redraw);
        }
        if self.model.agent.is_some() {
            return None;
        }
        let act = self.composer.menu_key(&self.status);
        self.handle_composer_action(act, now)
    }

    pub fn text(&mut self, text: &str, now: Instant) -> Option<PaneEvent> {
        self.release_covered_ask();
        if text.is_empty()
            || self.ui.overlay_open()
            || self.panel.overlay_open()
            || self.work_list_open()
            || self.revert_owns_keys()
            || self.outgoing_focus.is_some()
        {
            return None;
        }
        if self.find_focused()
            && let Some(find) = self.ui.find_mut()
        {
            let o = self.find_input.text(&mut find.field, text);
            if o == FieldOutcome::Edited {
                self.ui.find_edited(now);
            }
            return o.redraw().then_some(PaneEvent::Redraw);
        }
        if self.asks.has_focus() && !self.composer.popup_open() {
            let ev = self.asks.text(text, now);
            return self.handle_ask_event(ev);
        }
        if self.plan.focused && !self.plan.editing() {
            return Some(PaneEvent::Redraw);
        }
        if self.plan.focused {
            return self.plan.field_mut().text_input(text).redraw().then_some(PaneEvent::Redraw);
        }
        if self.child_box.focused {
            return self.child_box.input.text(&mut self.child_box.field, text).redraw().then_some(PaneEvent::Redraw);
        }
        if self.model.agent.is_some() {
            return None;
        }
        let act = self.composer.text_input(text);
        self.handle_composer_action(act, now)
    }

    pub fn paste(&mut self, text: &str, html: Option<&str>, now: Instant) -> Option<PaneEvent> {
        self.release_covered_ask();
        if text.is_empty()
            || self.ui.overlay_open()
            || self.panel.overlay_open()
            || self.work_list_open()
            || self.revert_owns_keys()
            || self.outgoing_focus.is_some()
        {
            return None;
        }
        if self.find_focused()
            && let Some(find) = self.ui.find_mut()
        {
            let o = self.find_input.text(&mut find.field, text);
            if o == FieldOutcome::Edited {
                self.ui.find_edited(now);
            }
            return o.redraw().then_some(PaneEvent::Redraw);
        }
        if self.asks.has_focus() && !self.composer.popup_open() {
            let ev = self.asks.paste(text, now);
            return self.handle_ask_event(ev);
        }
        if self.plan.focused && !self.plan.editing() {
            return Some(PaneEvent::Redraw);
        }
        if self.plan.focused {
            return self.plan.field_mut().text_input(text).redraw().then_some(PaneEvent::Redraw);
        }
        if self.child_box.focused {
            return self.child_box.input.text(&mut self.child_box.field, text).redraw().then_some(PaneEvent::Redraw);
        }
        if self.model.agent.is_some() {
            return None;
        }
        if self.composer.picker_has_filter() {
            let act = self.composer.text_input(text);
            return self.handle_composer_action(act, now);
        }
        let act = self.composer.paste_text(text.to_owned(), html.map(str::to_owned), false);
        self.handle_composer_action(act, now)
    }

    #[cfg(test)]
    pub fn preedit(&mut self, preedit: Option<Preedit>) -> Option<PaneEvent> {
        self.release_covered_ask();
        if self.ui.overlay_open()
            || self.panel.overlay_open()
            || self.work_list_open()
            || self.revert_owns_keys()
            || self.outgoing_focus.is_some()
        {
            return None;
        }
        if self.find_focused()
            && let Some(find) = self.ui.find_mut()
        {
            let o = self.find_input.preedit(&mut find.field, preedit);
            return o.redraw().then_some(PaneEvent::Redraw);
        }
        if self.asks.has_focus() && !self.composer.popup_open() {
            let ev = self.asks.preedit(preedit);
            return self.handle_ask_event(ev);
        }
        if self.plan.focused && !self.plan.editing() {
            return Some(PaneEvent::Redraw);
        }
        if self.plan.focused {
            return self.plan.field_mut().preedit_input(preedit).redraw().then_some(PaneEvent::Redraw);
        }
        if self.child_box.focused {
            return self
                .child_box
                .input
                .preedit(&mut self.child_box.field, preedit)
                .redraw()
                .then_some(PaneEvent::Redraw);
        }
        if self.model.agent.is_some() {
            return None;
        }
        if preedit.is_some() {
            self.ui.blur();
        }
        let act = self.composer.preedit_input(preedit);
        self.handle_composer_action(act, Instant::now())
    }

    #[cfg(test)]
    pub fn ime_disabled(&mut self) -> Option<PaneEvent> {
        self.clear_all_preedits().then_some(PaneEvent::Redraw)
    }

    fn find_key(&mut self, name: Option<&KeyName>, mods: Mods, text: Option<&str>, now: Instant) -> Option<PaneEvent> {
        let Some(name) = name else {
            return match text.filter(|t| !t.is_empty()) {
                Some(t) => self.text(t, now),
                None => None,
            };
        };
        if !self.find_input.menu_open() {
            let only_shift = mods.shift && !mods.ctrl && !mods.alt;
            match name {
                KeyName::Escape => {
                    self.ui.find_close();
                    self.find_input.close_menu();
                    return Some(PaneEvent::Redraw);
                }
                KeyName::Enter | KeyName::F(3) => {
                    self.ui.find_step(!only_shift, now);
                    return Some(PaneEvent::Redraw);
                }
                KeyName::Up if mods.none() => {
                    self.ui.find_step(true, now);
                    return Some(PaneEvent::Redraw);
                }
                KeyName::Down if mods.none() => {
                    self.ui.find_step(false, now);
                    return Some(PaneEvent::Redraw);
                }
                KeyName::Char('c' | 'C') if mods.alt && !mods.ctrl => {
                    self.apply_find_control(FindControl::Case, now);
                    return Some(PaneEvent::Redraw);
                }
                KeyName::Char('w' | 'W') if mods.alt && !mods.ctrl => {
                    self.apply_find_control(FindControl::Word, now);
                    return Some(PaneEvent::Redraw);
                }
                KeyName::Char('r' | 'R') if mods.alt && !mods.ctrl => {
                    self.apply_find_control(FindControl::Regex, now);
                    return Some(PaneEvent::Redraw);
                }
                _ => {}
            }
        }
        let area = self.find_field_area();
        if let Some(find) = self.ui.find_mut() {
            let o = with_gfx(|gfx| self.find_input.key(&mut find.field, gfx, area, name, mods, text));
            if o == FieldOutcome::Edited {
                self.ui.find_edited(now);
            }
            return o.redraw().then_some(PaneEvent::Redraw);
        }
        None
    }

    fn apply_find_control(&mut self, control: FindControl, now: Instant) {
        match control {
            FindControl::Case => {
                if let Some(find) = self.ui.find_mut() {
                    find.options.match_case = !find.options.match_case;
                }
                self.ui.find_edited(now);
            }
            FindControl::Word => {
                if let Some(find) = self.ui.find_mut() {
                    find.options.whole_word = !find.options.whole_word;
                }
                self.ui.find_edited(now);
            }
            FindControl::Regex => {
                if let Some(find) = self.ui.find_mut() {
                    find.options.regex = !find.options.regex;
                }
                self.ui.find_edited(now);
            }
            FindControl::Previous => self.ui.find_step(true, now),
            FindControl::Next => self.ui.find_step(false, now),
            FindControl::Close => {
                self.ui.find_close();
                self.find_input.close_menu();
            }
            FindControl::Field | FindControl::Text => {}
        }
    }
}

fn action_record(text: String) -> Unsent {
    use crate::opencode_chat::{new_message_id, types::ACTION_ID_PREFIX};
    Unsent::new(format!("{ACTION_ID_PREFIX}{}", new_message_id()), text)
}

/// A row's Send now: whether it can go, and its tooltip (why not, when something must come first).
/// A queued row stops the running step; a held one needs nothing running and no message on its way.
fn send_now_button(gate: &SendNowGate, run: &RunState, state: &SendState) -> (bool, &'static str) {
    use crate::opencode_chat::session::send_now::ON_ITS_WAY;
    let (fits, tip) = match state {
        SendState::Queued => (*run == RunState::Running, if gate.native { NATIVE_STOP_TIP } else { SEND_NOW_TIP }),
        SendState::Held if gate.on_its_way => (false, ON_ITS_WAY),
        SendState::Held => {
            (matches!(run, RunState::Idle | RunState::Broken), if gate.native { NATIVE_HELD_TIP } else { HELD_TIP })
        }
        _ => (false, SEND_NOW_TIP),
    };
    match gate.wait {
        Some(why) if fits => (false, why),
        _ => (gate.ready && fits && gate.wait.is_none(), tip),
    }
}

fn single_line_preview(text: &str, max_chars: usize) -> String {
    text.split_whitespace()
        .scan(0usize, |chars, word| {
            *chars += word.chars().count() + 1;
            (*chars <= max_chars).then_some(word)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_elapsed(age: u64) -> String {
    match (age / 3600, (age / 60) % 60, age % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, seconds) => format!("{minutes}m {seconds:02}s"),
        (hours, minutes, seconds) => format!("{hours}h {minutes:02}m {seconds:02}s"),
    }
}

fn picker_models_equal(
    a: &[crate::opencode_chat::types::ModelInfo],
    b: &[crate::opencode_chat::types::ModelInfo],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.provider == y.provider
                && x.id == y.id
                && x.name == y.name
                && x.variants == y.variants
                && x.default_variant == y.default_variant
                && x.hidden_alias == y.hidden_alias
                && x.note == y.note
        })
}

fn pane_event_to_outcome(ev: Option<PaneEvent>, save: bool, checkpoint_send: bool) -> InputOutcome {
    let mut out =
        InputOutcome { handled: ev.is_some(), redraw: ev.is_some(), save, checkpoint_send, actions: Vec::new() };
    if let Some(ev) = ev {
        match ev {
            PaneEvent::Checkpoint => out.actions.push(HostAction::Checkpoint),
            PaneEvent::ChoosePictures => out.actions.push(HostAction::ChoosePictures),
            PaneEvent::NewSession => out.actions.push(HostAction::OpenSession(None)),
            PaneEvent::NativeAction(id) => out.actions.push(HostAction::NativeAction(id)),
            PaneEvent::NativeModelPickerOpened => out.actions.push(HostAction::NativeModelPickerOpened),
            PaneEvent::ReviewWork => out.actions.push(HostAction::ReviewWork),
            PaneEvent::OpenTerminal => out.actions.push(HostAction::OpenTerminal),
            PaneEvent::Copy(text) => out.actions.push(HostAction::Copy(text)),
            PaneEvent::Cut(text) => out.actions.push(HostAction::Cut(text)),
            PaneEvent::OpenLink(url) => out.actions.push(HostAction::OpenLink(url)),
            PaneEvent::Work(action) => out.actions.push(HostAction::Work(action)),
            PaneEvent::WorkerJob(job, dir) => out.actions.push(HostAction::ShowWorkerJob(job, dir)),
            PaneEvent::DiffComment(location) => out.actions.push(HostAction::DiffComment(location)),
            PaneEvent::Fork { prompt, draft } => out.actions.push(HostAction::Fork { prompt, draft }),
            PaneEvent::OpenModeMenu(anchor) => out.actions.push(HostAction::OpenModeMenu(anchor)),
            PaneEvent::AcceptPlan { revision, mode } => out.actions.push(HostAction::AcceptPlan { revision, mode }),
            PaneEvent::PickMode(mode) => out.actions.push(HostAction::PickMode(mode)),
            PaneEvent::Handover => out.actions.push(HostAction::Handover),
            PaneEvent::Clear { from_editor } => out.actions.push(HostAction::Clear { from_editor }),
            PaneEvent::OpenGoal { text, from_editor } => out.actions.push(HostAction::OpenGoal { text, from_editor }),
            PaneEvent::TogglePinCommand(name) => out.actions.push(HostAction::TogglePinCommand(name)),
            PaneEvent::Redraw => {}
        }
    }
    out
}

impl OpenCodePane {
    /// A connected, loaded session that is still there: its run state and shells can be believed.
    fn live_session(&self) -> bool {
        self.attached()
            && !self.status.deleted
            && !self.status.session_missing
            && !self.status.history_failed
            && self.status.session.as_deref().is_some_and(crate::opencode_chat_tab::valid_id)
    }
}

impl ChatPane for OpenCodePane {
    fn has_plan_draft(&self) -> bool {
        self.plan.has_draft()
    }

    #[cfg(test)]
    fn stage_plan_draft(&mut self) {
        self.plan.field_mut().set_text("A pending plan edit");
    }

    fn remote_parent(&self) -> Option<crate::remote::Parent> {
        self.port.remote_parent()
    }

    #[cfg(test)]
    fn pick_native_model(&mut self, model: crate::opencode_chat::types::ModelRef) {
        self.handle_composer_action(ComposerAction::PickModel(model), Instant::now());
    }
    #[cfg(test)]
    fn model_picker_rows(&self) -> Option<Vec<(String, bool)>> {
        self.composer.model_picker_rows()
    }
    fn sync_native_models(&mut self, models: Vec<crate::native_chat::ModelLookupEntry>, note: Option<String>) -> bool {
        self.port.update_native_models(models.clone(), note.clone());
        let before_models = self.status.models.clone();
        let before_unlisted = self.status.native_model_unlisted;
        let before_note = self.status.native_models_note.clone();
        let changed = crate::native_chat::apply_models_to_status(&mut self.status, &models, note);
        let picker_changed = !picker_models_equal(&before_models, &self.status.models)
            || before_unlisted != self.status.native_model_unlisted
            || before_note != self.status.native_models_note;
        let rebuilt = if picker_changed { self.composer.refresh_model_picker(&self.status) } else { false };
        rebuilt || changed
    }
    fn sync_native_context_window(&mut self, window: Option<u64>) -> bool {
        self.port.update_native_context_window(window);
        let ctx = &mut self.status.panels.context;
        let percent = ctx
            .tokens
            .zip(window.filter(|w| *w > 0))
            .map(|(tokens, w)| ((100 * tokens) as f64 / w as f64).round() as u32);
        if ctx.limit == window && ctx.percent == percent {
            return false;
        }
        ctx.limit = window;
        ctx.percent = percent;
        true
    }
    fn native_compaction(
        &mut self,
        settings: &claude_switch_core::Config,
        point: claude_switch_core::compact::HardPoint,
    ) {
        let prefs = &settings.compact;
        self.panel.compaction = Some(panel::compaction_note(
            prefs.auto,
            point,
            self.status.panels.context.limit,
            settings.helpers.handover_writer(prefs),
        ));
    }
    fn open_find(&mut self) {
        if !self.is_welcome() {
            self.revert.close();
            self.asks.clear_focus();
            self.outgoing_focus = None;
            self.ui.find_open();
            self.ui.pointer_lost();
        }
    }
    #[cfg(test)]
    fn send_stop(&mut self) {
        assert!(self.port.send(Command::Stop));
        self.stop_submissions();
    }
    #[cfg(test)]
    fn send_port_command(&mut self, cmd: Command) -> bool {
        self.port.send(cmd)
    }
    #[cfg(test)]
    fn take_side_question(&mut self) -> Option<btw::SideQuestion> {
        Some(std::mem::take(&mut self.side_question))
    }

    fn set_idle_notice(&mut self, notice: Option<&'static str>) {
        if let Some(old) = self.idle_notice
            && notice != Some(old)
        {
            self.composer.drop_notice(old);
        }
        self.idle_notice = notice;
    }

    fn sync_composer_prefs(&mut self, prefs: NativeComposerPrefs) {
        self.plan.sync_rules(prefs.all_tools);
        self.composer.native_prefs = prefs;
    }

    fn restore_side_question(&mut self, mut side: btw::SideQuestion) {
        side.cancel();
        side.rect = Rect::default();
        self.side_question = side;
    }

    fn cancel_side_question(&mut self) {
        self.side_question.job = None;
    }

    fn take_ui_state(&mut self) -> Option<crate::view::opencode::PaneUiState> {
        self.composer.cancel();
        let composer = std::mem::replace(&mut self.composer, Composer::new(DraftText::default()));
        let anchor = self.anchor();
        let reading_offset = self.ui.reading_offset();
        let find = self.ui.take_find();
        let panel = self.panel.state();
        let side_question = std::mem::take(&mut self.side_question);
        self.child_box.switch(None);
        let child_box = std::mem::take(&mut self.child_box);
        self.plan.cancel();
        let plan = std::mem::take(&mut self.plan);
        Some(PaneUiState { composer, child_box, plan, anchor, reading_offset, find, panel, side_question })
    }

    fn restore_ui_state(&mut self, mut state: crate::view::opencode::PaneUiState, keep_composer: bool) {
        if keep_composer {
            let wake = self.composer.wake.clone();
            let native = self.native;
            state.composer.cancel();
            state.composer.native = native;
            if wake.is_some() {
                state.composer.wake = wake;
            }
            state.composer.follow_folder(&self.composer);
            self.composer = state.composer;
        }
        if keep_composer {
            self.plan = state.plan;
            self.plan.sync(&self.status, self.port.as_ref());
        }
        self.child_box = state.child_box;
        self.child_box.switch(self.model.agent.as_ref());
        self.panel.restore_state(state.panel);
        if let Some(find) = state.find {
            self.ui.restore_find(find);
        }
        self.restore_side_question(state.side_question);
        if state.anchor.is_none()
            && let Some(offset) = state.reading_offset
        {
            self.ui.restore_reading_offset(offset);
        }
    }

    #[cfg(test)]
    fn find_query(&self) -> Option<String> {
        self.ui.find().map(|f| f.field.text().to_owned())
    }

    #[cfg(test)]
    fn panel_state_for_test(&self) -> crate::view::opencode::panel::PanelState {
        self.panel.state()
    }

    #[cfg(test)]
    fn set_panel_state_for_test(&mut self, open: Option<bool>, side: Option<crate::view::chat::Side>) {
        self.panel.set_state_for_test(open, side);
    }

    #[cfg(test)]
    fn set_reading_offset_for_test(&mut self, offset: f32) {
        self.ui.restore_reading_offset(offset);
    }
    fn fork_preview(&self, id: String, prompt: &str) -> Option<claude_switch_agent::Session> {
        self.port.fork_preview(id, prompt)
    }

    fn port_is_held(&self, id: &str) -> bool {
        self.port.native_is_held(id)
    }

    fn draft_notice(&mut self, text: &str) {
        self.composer.set_notice(text);
    }

    fn append_diff_comment(
        &mut self,
        comment: &crate::opencode_chat::panels::DiffComment,
        text: &str,
    ) -> Result<(), String> {
        if !comment.matches(&self.status.panels.diff) {
            return Err("The diff changed. Select the lines again.".into());
        }
        let annotation = format!("{}\n{text}", comment.location);
        matches!(self.composer.quote(&annotation), ComposerAction::Inserted)
            .then_some(())
            .ok_or_else(|| "The comment could not fit in the message box.".into())
    }
    #[cfg(test)]
    fn reading_offset(&self) -> Option<f32> {
        self.ui.reading_offset()
    }

    fn anchor(&self) -> Option<crate::view::ChatAnchor> {
        if let Some(root) = &self.root_position {
            return root.anchor.clone();
        }
        let mut anchor = self.ui.anchor(self.status.session.as_deref()?)?;
        anchor.message = Some(self.painted_ids.get(&anchor.item().offset)?.clone());
        Some(anchor)
    }

    fn restore_anchor(&mut self, pending: &mut Option<crate::view::ChatAnchor>) {
        if self.model.agent.is_some() {
            return;
        }
        let Some(mut anchor) = pending.take() else { return };
        if self.ui.navigated() || self.status.session.as_ref() != Some(&anchor.session) {
            return;
        }
        if self.locate_message(&mut anchor) {
            self.ui.restore_anchor(anchor);
            return;
        }
        if anchor.waiting == Some(self.status.earlier_result) {
            *pending = Some(anchor);
        } else if self.status.has_earlier
            && anchor.pages < crate::view::ChatAnchor::MAX_PAGES
            && !(anchor.pages > 0 && self.status.earlier_failed)
        {
            self.model.earlier();
            self.flush_earlier();
            if self.earlier_pending {
                anchor.pages += 1;
                anchor.waiting = Some(self.status.earlier_result);
                *pending = Some(anchor);
            }
        }
    }

    fn attention_status(&self) -> Option<&Status> {
        Some(&self.status)
    }

    fn attached(&self) -> bool {
        matches!(self.status.link, LinkState::Ready { .. })
            && !self.status.wrong_location
            && !self.status.session_sync_pending
            && (self.status.session.is_none() || self.status.loaded)
    }

    fn switching_blocked(&self) -> bool {
        // A missing or failed picture's chip goes along with the draft: only one still loading waits.
        self.composer.unsaved_pictures() || self.sends_unsettled()
    }

    fn arm_handover(&mut self) -> Option<String> {
        let id = crate::opencode_chat::new_message_id();
        self.arm_handover_as(id.clone());
        Some(id)
    }

    fn handover_id(&self) -> Option<String> {
        self.handover
            .as_ref()
            .map(|(record, _)| record.id.clone())
            .or_else(|| self.attach().unsent.into_iter().rfind(|u| u.text.handover).map(|u| u.id))
    }

    fn arm_native_handover(&mut self, record: Unsent) {
        self.handover = Some((record, true));
    }

    #[cfg(test)]
    fn send_held_now(&self, id: String) {
        assert!(self.port.send(Command::SendNow { id }));
    }

    fn hold_native_messages(&mut self, messages: Vec<Unsent>) {
        let retry = self.submit_adoptions(messages);
        self.unadopted_unsent.extend(retry);
    }

    fn hold_handover(&mut self, text: Option<String>, reason: &str) {
        self.handover = None;
        if let Some(text) = text {
            self.hold_native_messages(vec![Unsent::handover(text)]);
        }
        self.composer.set_notice(reason);
    }

    /// The box's own text waits to go as a handover's first message. A native handover kept
    /// apart from the box is not one: another destination never gets it by itself.
    fn handover_armed(&self) -> bool {
        self.handover
            .as_ref()
            .is_some_and(|(record, separate)| !separate && record.text == self.composer.saved_draft().prompt)
    }

    fn stage_handover(&mut self, _now: Instant) -> bool {
        let Some((record, separate)) = self.handover.as_ref() else { return false };
        // A summary kept apart from the box has nothing to do with the pictures in it.
        let boxed =
            !separate && (record.text != self.composer.saved_draft().prompt || self.composer.picture_issue().is_some());
        if boxed || self.status.session.is_some() || self.sends_unsettled() {
            if let Some((record, true)) = self.handover.take() {
                self.hold_native_messages(vec![record]);
            }
            return false;
        }
        if matches!(self.status.link, LinkState::Connecting | LinkState::Starting)
            || (matches!(self.status.link, LinkState::Ready { .. }) && self.status.session_sync_pending)
        {
            return false;
        }
        let (record, separate) = self.handover.take().unwrap();
        if !self.attached() {
            if separate {
                self.hold_native_messages(vec![record]);
                self.composer.set_notice("Handover held. Check the connection and send it from the outgoing list.");
            } else {
                self.composer.set_notice("Handover not sent. Check the connection and send it from the box.");
            }
            return false;
        }
        self.defer_checkpoint = true;
        if separate {
            self.stage_send(StagedOpKind::Handover { record, separate });
        } else if let ComposerAction::Send { prompt: text, .. } =
            self.composer.try_send(&self.status, self.outgoing_count())
        {
            self.stage_prompt_with_id(record.id, text, true, composer::DraftCleanup::FullDraft);
        }
        self.defer_checkpoint = false;
        self.has_untagged_staged_ops()
    }

    fn answers(&self) -> Option<&Asks> {
        Some(&self.asks)
    }

    fn asks_mut(&mut self) -> Option<&mut Asks> {
        Some(&mut self.asks)
    }

    fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, ctx: DrawCtx) -> bool {
        self.mouse = ctx.mouse;
        self.usage_open = ctx.usage_open;
        self.set_blink(ctx.blink);
        self.set_reading(ctx.reading);
        self.set_terminal_colours(ctx.scheme);
        self.set_diff_colours(ctx.diff);
        self.set_high_contrast(ctx.high_contrast);
        OpenCodePane::draw(self, p, pal, area, ctx.now, ctx.motion, ctx.focused);
        self.animating()
    }

    fn key(&mut self, now: Instant, key: &KeyPress) -> InputOutcome {
        let before_draft = self.composer.durable_draft();
        self.defer_checkpoint = true;
        let ev = OpenCodePane::key(self, key.name.as_ref(), key.mods, key.text.as_deref(), key.repeat, now);
        self.defer_checkpoint = false;
        let checkpoint_send = self.has_untagged_staged_ops();
        let save = checkpoint_send || self.composer.durable_draft() != before_draft;
        pane_event_to_outcome(ev, save, checkpoint_send)
    }

    fn text(&mut self, now: Instant, text: &str) -> InputOutcome {
        let before = self.composer.durable_draft();
        let event = OpenCodePane::text(self, text, now);
        pane_event_to_outcome(event, self.composer.durable_draft() != before, false)
    }

    fn copied_to_clipboard(&mut self, text: &str) {
        self.ui.copied_to_clipboard(text);
    }

    fn complete_cut(&mut self, text: &str) -> bool {
        self.model.agent.is_none() && self.composer.complete_cut(text)
    }

    fn attach_pictures(&mut self, files: &[PathBuf]) {
        if self.model.agent.is_none()
            && !self.ui.overlay_open()
            && !self.panel.overlay_open()
            && !self.work_list_open()
            && !self.revert_owns_keys()
        {
            self.composer.attach_files(files);
        }
    }

    fn paste_picture(&mut self) {
        if self.model.agent.is_none()
            && !self.ui.overlay_open()
            && !self.panel.overlay_open()
            && !self.work_list_open()
            && !self.revert_owns_keys()
            && self.outgoing_focus.is_none()
            && !self.find_focused()
            && !self.asks.has_focus()
            && !self.composer.popup_open()
        {
            self.composer.paste_picture(false);
        }
    }

    fn paste(&mut self, now: Instant, text: &str, html: Option<&str>) -> InputOutcome {
        let before_draft = self.composer.durable_draft();
        let ev = OpenCodePane::paste(self, text, html, now);
        let save = self.composer.durable_draft() != before_draft;
        pane_event_to_outcome(ev, save, false)
    }

    fn pointer_press(&mut self, now: Instant, x: f32, y: f32, button: Button, clicks: u32, mods: Mods) -> InputOutcome {
        let before_draft = self.composer.durable_draft();
        let ev = OpenCodePane::pointer_press(self, x, y, button, clicks, mods, now);
        let save = self.composer.durable_draft() != before_draft;
        pane_event_to_outcome(ev, save, false)
    }

    fn pointer_move(&mut self, now: Instant, x: f32, y: f32, _mods: Mods) -> InputOutcome {
        let ev = OpenCodePane::pointer_move(self, x, y, now);
        pane_event_to_outcome(ev, false, false)
    }

    fn pointer_release(&mut self, now: Instant, x: f32, y: f32, button: Button, mods: Mods) -> InputOutcome {
        let before_draft = self.composer.durable_draft();
        self.defer_checkpoint = true;
        let ev = OpenCodePane::pointer_release(self, x, y, button, mods, now);
        self.defer_checkpoint = false;
        let checkpoint_send = self.has_untagged_staged_ops();
        let save = checkpoint_send || self.composer.durable_draft() != before_draft;
        pane_event_to_outcome(ev, save, checkpoint_send)
    }

    fn pointer_leave(&mut self) -> bool {
        OpenCodePane::pointer_left(self)
    }

    fn wheel(&mut self, now: Instant, x: f32, y: f32, dx: f32, dy: f32, precise: bool) -> bool {
        self.wheel_input(x, y, dx, dy, now, precise).is_some()
    }

    fn focus(&mut self, _now: Instant, focused: bool) -> bool {
        OpenCodePane::focus(self, focused)
    }

    fn leave_tab(&mut self) {
        self.ui.suspend_motion();
        self.lost_press();
        self.composer.leave_tab();
        self.browse_on_ready = false;
    }

    fn shown_changed(&mut self, shown: bool, now: i64) {
        if shown {
            // A hidden chat drains its updates as they come: what it holds now arrived while away,
            // up to its newest entry.
            let end = self
                .model
                .items
                .keys()
                .next_back()
                .map(|id| claude_switch_core::transcript::ItemId { offset: id.offset, block: id.block + 1 });
            self.ui.tab_shown(&self.model, end);
        } else {
            self.ui.tab_left(now);
        }
    }

    fn session_chosen(&mut self) {
        self.browse_on_ready = false;
    }

    fn press_lost(&mut self) {
        self.lost_press();
    }

    fn context_menu_key(&mut self, now: Instant) -> bool {
        self.menu_key(now).is_some()
    }

    fn tick(&mut self, now: Instant) -> InputOutcome {
        let before_draft = self.composer.durable_draft();
        let before_attach = self.attach();
        let redraw = OpenCodePane::tick(self, now);
        let save = self.composer.durable_draft() != before_draft || self.attach() != before_attach;
        InputOutcome { handled: redraw, redraw, save, checkpoint_send: false, actions: self.session_actions(now) }
    }

    fn agent_workers(&self) -> &[crate::opencode_chat::panels::WorkerRun] {
        &self.status.panels.workers
    }

    fn agent_view(&self, id: &str) -> Option<crate::opencode_chat::panels::AgentView> {
        let child = self.status.panels.children.iter().find(|c| c.id == id)?.clone();
        let facts = panel::child_facts(&child, &self.folder, self.native);
        let call = self.call_of(&panel::Key::Child(id.to_owned())).is_some();
        Some(crate::opencode_chat::panels::AgentView { child, facts, call })
    }

    fn show_agent_call(&mut self, id: &str) -> bool {
        self.call_of(&panel::Key::Child(id.to_owned())).is_some_and(|at| self.ui.jump_to_tool(&self.model, at))
    }

    fn open_agent(&mut self, id: &str, message: bool) -> bool {
        let there = self.status.panels.children.iter().any(|c| c.id == id);
        if there {
            self.view_child(id.to_owned(), message);
        }
        there
    }

    fn stop_agent(&mut self, id: &str, started: i64) {
        let there = |c: &crate::opencode_chat::panels::Child| c.id == id && c.started == started;
        if self.status.panels.children.iter().any(|c| there(c) && panel::controllable(c)) {
            let request = crate::opencode_chat::panels::PanelRequest::StopChild { id: id.to_owned(), started };
            let _ = self.port.send(Command::Panel(request));
        }
    }

    fn show_worker_call(&mut self, job: &str) -> bool {
        self.worker_call(job).is_some_and(|at| self.ui.jump_to_tool(&self.model, at))
    }

    fn worker_deadline(&self) -> Option<Instant> {
        self.workers.deadline()
    }
    fn tick_workers(&mut self, now: Instant) {
        self.workers.tick(now);
    }
    fn deadline(&self) -> Option<Instant> {
        self.next_deadline()
    }

    fn drain(&mut self, now: Instant) -> Drained {
        let before_title = self.title().map(str::to_owned);
        let before_running = (self.running(), self.background_running());
        let before_attach = self.attach();
        let before_draft = self.composer.durable_draft();
        let changed = OpenCodePane::drain(self);
        if !changed {
            return Drained::default();
        }
        let strip = self.title().map(str::to_owned) != before_title
            || (self.running(), self.background_running()) != before_running;
        let save = self.attach() != before_attach || self.composer.durable_draft() != before_draft;
        let actions = self.session_actions(now);
        Drained { changed, strip, save, actions }
    }

    fn cursor(&self, x: f32, y: f32) -> Cursor {
        OpenCodePane::cursor(self, x, y)
    }

    fn title(&self) -> Option<&str> {
        self.status.title.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    fn clear_editor_command_text(&mut self, name: &str) {
        self.composer.clear_editor_command_text(name);
    }

    fn has_clear_residual_draft(&self, from_editor: bool) -> bool {
        self.composer.has_clear_residual_draft(from_editor)
    }

    fn clear_draft_fingerprint(&self) -> (usize, usize, usize) {
        self.composer.clear_draft_fingerprint()
    }

    fn draft(&self) -> Option<DraftText> {
        let text = self.composer.durable_draft();
        text.has_content().then(|| text.as_ref().clone())
    }

    fn unsaved_pictures(&self) -> bool {
        self.composer.unsaved_pictures()
    }

    fn composer_notice(&self) -> Option<String> {
        self.composer.limit_notice().map(str::to_owned)
    }

    fn set_composer_notice(&mut self, notice: &str) {
        self.composer.set_notice(notice);
    }

    fn fail_pending_pictures(&mut self, reason: &str) -> bool {
        self.composer.fail_pending_pictures(reason)
    }

    #[cfg(test)]
    fn inject_pending_picture(
        &mut self,
        bytes: usize,
    ) -> std::sync::mpsc::Sender<Result<claude_switch_core::transcript::Picture, &'static str>> {
        self.composer.inject_pending_picture(bytes)
    }

    fn attach(&self) -> Attach {
        OpenCodePane::attach(self)
    }

    fn adopt_native_work(&mut self, draft: Option<DraftText>, mut unsent: Vec<Unsent>) {
        let live_prompt = self.composer.saved_draft().prompt.clone();
        let can_fill = !self.composer.saved_draft().has_content();
        let existing_unsent = self.attach().unsent;
        let has_held_draft = |prompt: &PromptText, extra: &[Unsent]| {
            existing_unsent.iter().any(|u| u.is_draft() && u.text == *prompt)
                || self.unadopted_unsent.iter().any(|u| u.is_draft() && u.text == *prompt)
                || extra.iter().any(|u| u.is_draft() && u.text == *prompt)
        };
        // Drop duplicate incoming unsent records (same id, or draft matching live composer / held draft).
        unsent.retain(|u| {
            if existing_unsent.iter().any(|e| e.id == u.id) || self.unadopted_unsent.iter().any(|e| e.id == u.id) {
                return false;
            }
            if u.is_draft() && ((!can_fill && u.text == live_prompt) || has_held_draft(&u.text, &[])) {
                return false;
            }
            true
        });
        let draft = draft
            .filter(DraftText::has_content)
            .or_else(|| if can_fill { Unsent::take_draft(&mut unsent) } else { None });
        if let Some(draft) = draft
            && (!can_fill || !self.composer.put_back(&draft.prompt))
        {
            let same_as_live = !can_fill && draft.prompt == live_prompt;
            if !same_as_live && !has_held_draft(&draft.prompt, &unsent) {
                unsent.push(Unsent::draft(draft.prompt));
            }
        }
        self.unadopted_unsent.extend(unsent);
        self.drain();
    }

    fn running(&self) -> bool {
        // A lost link leaves the last run state in place until the next sync.
        self.live_session() && matches!(self.status.run, RunState::Running | RunState::Stopping)
    }

    fn background_running(&self) -> bool {
        self.live_session()
            && (self.status.panels.shells.iter().any(|shell| shell.state.active())
                || (self.native
                    && (self.status.panels.children.iter().any(|child| child.state.active())
                        || self.status.panels.workers.iter().any(crate::opencode_chat::panels::WorkerRun::live)
                        || self.status.native_writing
                        || self.status.native_goal.as_ref().is_some_and(|goal| goal.checking))))
    }

    fn awaiting_checkpoint(&self) -> bool {
        !self.pending_ops.is_empty()
    }

    fn tag_staged_ops(&mut self, seq: u64) {
        OpenCodePane::tag_staged_ops(self, seq);
    }

    fn dispatch_staged_ops(&mut self, up_to_gen: u64) -> bool {
        OpenCodePane::dispatch_staged_ops(self, up_to_gen)
    }

    fn rollback_staged_ops(&mut self, up_to_gen: u64, notice: &str) -> bool {
        OpenCodePane::rollback_staged_ops(self, up_to_gen, notice)
    }
}

#[cfg(test)]
impl OpenCodePane {
    pub(crate) fn set_workers_for_test(&mut self, workers: Vec<crate::opencode_chat::panels::WorkerRun>) {
        self.status.panels.workers = workers;
        self.mask_workers();
        self.panel.observe_order(&self.status.panels);
        self.refresh_work_list();
    }

    pub(crate) fn working_label_for_test(&mut self, now: Instant) -> Option<String> {
        self.sync_working(now);
        self.ui.working_label().map(str::to_owned)
    }

    pub fn stop_button_rect(&self) -> Option<Rect> {
        self.composer.hit_rect(composer::ToolbarHit::Stop)
    }

    pub fn redo_button_rect(&self, p: &mut Painter) -> Option<Rect> {
        self.composer.notice_action_rect(p, composer::TEST_REDO_ID)
    }

    fn revert_confirm_open(&self) -> bool {
        self.revert.is_open()
    }

    fn revert_confirm_hit_rect(&self, hit: revert::RevertHit) -> Option<Rect> {
        self.revert.test_hit_rect(hit)
    }

    fn outgoing_hit_rect(&self, target: &OutgoingHit) -> Option<Rect> {
        self.outgoing_hits.iter().rev().find_map(|(r, h)| (h == target).then_some(*r))
    }

    fn paste_into_composer(&mut self, plain: String, html: Option<String>, as_plain: bool) -> bool {
        self.composer.paste_text(plain, html, as_plain).taken()
    }

    pub fn set_panel_open(&mut self, open: bool) {
        self.panel.set_open(open);
    }

    pub fn open_diff_overlay(&mut self, index: usize) {
        self.panel.open_diff(index);
    }

    pub fn panel_is_open(&self) -> bool {
        self.panel.is_open()
    }

    pub fn panel_overlay_open(&self) -> bool {
        self.panel.overlay_open()
    }
}
