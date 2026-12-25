//! Chat's conservative PTY input gate and per-tab state.
mod cli_state;
pub(super) mod clipboard;
pub(in crate::view) mod commands;
pub(crate) mod composer;
mod drawer_panes;
pub(in crate::view) mod editor;
pub(crate) mod effort;
pub(crate) mod goal;
mod in_place;
mod input;
mod layout;
pub(crate) mod limit_wait;
pub(crate) mod mcp_warning;
pub(super) mod paint;
mod pasted;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod platform_shots;
pub(super) mod popups;
pub(super) mod question;
mod queued;
#[cfg(test)]
pub(crate) mod readme_shots;
pub(in crate::view) mod recall;
mod rename;
mod rich_clean;
mod rich_paste;
mod screen_context;
mod screen_report;
mod shell;
mod shortcuts;
#[cfg(test)]
mod shots;
pub(super) mod side;
pub(crate) mod stream;
pub(super) mod submission;
mod terminal_card;
mod undo;
pub(in crate::view) mod welcome;

pub(in crate::view) use super::pasted::{line_breaks, paste_summary};
pub(crate) use clipboard::copy_text;

/// OpenCode also needs the original line endings before deciding whether to
/// make a card. Its composer chooses separately when to use clipboard HTML.
pub(crate) fn clipboard_plain() -> Result<Option<String>, &'static str> {
    clipboard::text(false)
}

#[cfg(test)]
pub(crate) const CLIPBOARD_BUSY: &str = clipboard::BUSY;

pub(crate) use commands::handover_plugin_installed;
pub(crate) use commands::valid_name as valid_command_name;
pub(crate) use drawer_panes::shell_grid;
pub(crate) use in_place::{clear_may_have_run, no_longer_covers, rest_blocker, visible_blocker};
pub use input::Control;
pub use input::layout_shortcut;
pub use layout::Layout;
pub use paint::STRIP_RESERVE;
pub(in crate::view) use paint::button;
pub use paint::strip_button;
pub(in crate::view) use queued::Each as QueuedEach;
pub(in crate::view) use queued::Shown as QueuedShown;
#[cfg(test)]
pub(in crate::view) use queued::StreamQueued;
pub(in crate::view) use rich_paste::pasted as rich_paste;
pub use shortcuts::MenuMode;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{ChatInfo, ChatPhase};
use mdshared_ui::gfx::Rect;

use editor::ComposerEditor;
use submission::{ClipboardOffer, ImageWait, Intent, Queue};

pub const QUIET: Duration = Duration::from_millis(750);
const TOOL_WAIT: Duration = Duration::from_secs(4);
/// How long a submitted message may take to show on the screen before the screen as it stands
/// counts again (the CLI normally redraws within milliseconds).
const SENT_WAIT: Duration = Duration::from_secs(5);
/// A key in the message box this recently: the user is typing there.
const TYPING: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Tool,
    Bell,
    Slash,
    Permission,
    Identity,
    Ended,
    /// Claude asked a question the card in the conversation can answer.
    Question,
    /// Claude asked a question, but Chat cannot safely drive the screen.
    QuestionTerminal,
    /// A permission prompt the card in the conversation can answer.
    Approval,
    /// A CLI menu or dialog the card in the conversation shows.
    Menu,
    /// A line like the blocked-calls list's footer is just above the input, and nothing tells
    /// whether it is the list's or quoted (`question::screens::BlockedSeen::Undecided`).
    BlockedFooter,
    /// Claude Code's terminal is so short that every row above its input box has text and could
    /// be the end of the blocked-calls list's footer, its start scrolled off
    /// (`question::screens::BlockedSeen::Cut`).
    ShortTerminal,
    /// A stream tab's Claude Code has not answered `initialize` yet, or follows a reset.
    Starting,
    /// A stream tab's rewind is on its way: the conversation may change under the message.
    Rewinding,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tool => "Claude Code may be waiting for your answer in the terminal.",
            Self::Bell => "The terminal rang its bell. Check the terminal.",
            Self::Slash => "Claude Code commands are shown in the terminal.",
            Self::Permission => "Answer the permission question in the terminal.",
            Self::Identity => "The current session could not be verified. Check the terminal.",
            Self::Ended => "Claude Code has ended.",
            Self::Question => "Answer Claude's question above.",
            Self::QuestionTerminal => "Answer Claude's question in the terminal.",
            Self::Approval => "Answer Claude's request above.",
            Self::Menu => "Choose in Claude Code's menu above, or open the terminal.",
            Self::BlockedFooter => {
                "A line like the blocked-calls list's footer is just above Claude Code's input, perhaps \
                 quoted in a reply, and Chat cannot tell which. If no list is open, send this message from \
                 the terminal; Chat sends again once Claude's answer has pushed that line up."
            }
            Self::ShortTerminal => {
                "Claude Code's terminal is too short for Chat to read what is above its input. Make the terminal taller, or send this message from the terminal."
            }
            Self::Starting => "Starting Claude Code…",
            Self::Rewinding => "Rewinding…",
        }
    }

    /// Why keys are held for what the screen shows of the blocked-calls list.
    fn blocked(seen: question::screens::BlockedSeen) -> Self {
        match seen {
            question::screens::BlockedSeen::Dialog => Self::Menu,
            question::screens::BlockedSeen::Undecided => Self::BlockedFooter,
            question::screens::BlockedSeen::Cut => Self::ShortTerminal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Ready,
    Running,
    Check,
    Ended,
}

#[derive(Clone, Copy)]
struct Signals<'a> {
    phase: Option<ChatPhase>,
    fresh: bool,
    pending_for: Option<Duration>,
    quiet_for: Duration,
    title: &'a str,
    bell: bool,
    slash: bool,
    ended: bool,
    bracketed: bool,
    alternate: bool,
    /// The screen shows the CLI's input idle: a quiet, visibly empty prompt and no working line.
    idle: bool,
    /// The screen shows the CLI's working line.
    working: bool,
    /// The CLI's input holds text.
    typed: bool,
    /// The screen shows the CLI's input at rest (empty or not): quiet, with no working line.
    resting: bool,
    /// Claude waits for a Code Mode script of its own, and no dialog has the input box's place.
    polling: bool,
}

/// The CLI's live input box is on the screen: no prompt or menu has its place.
pub(crate) fn input_box_shown(screen: &mdshared_term::Screen) -> bool {
    question::screens::input_box(screen).is_some()
}

/// Claude Code asks whether to run a call that auto mode blocked (`question::run_anyway`).
pub(crate) fn run_anyway_waits(screen: &mdshared_term::Screen) -> bool {
    question::run_anyway::waits(screen)
}

fn assess(s: Signals<'_>) -> (Gate, Option<Reason>) {
    if s.ended {
        return (Gate::Ended, Some(Reason::Ended));
    }
    // The screen is what the next key meets. A quiet, visibly empty input with no working line is
    // ready whatever the transcript last said: it lags, it has no record for a resumed session's
    // first prompt, and after an interruption its last record still reads as a running turn.
    if s.idle && s.bracketed && !s.alternate {
        return (Gate::Ready, None);
    }
    // A bell under the CLI's working line asks for nothing: the turn is running.
    if s.bell && !s.working {
        return (Gate::Check, Some(Reason::Bell));
    }
    if s.slash {
        return (Gate::Check, Some(Reason::Slash));
    }
    // A pending tool with a silent terminal may be waiting for an answer Chat cannot read; under
    // the CLI's working line it is only slow.
    // So may a turn whose terminal has been silent for seconds with no working line: the CLI
    // then shows something Chat has no card for.
    let silent_tool = s.pending_for.is_some_and(|age| age >= TOOL_WAIT) && s.quiet_for >= QUIET;
    let silent_turn = s.fresh && s.phase == Some(ChatPhase::Active) && s.quiet_for >= TOOL_WAIT && !s.typed;
    if (silent_tool || silent_turn) && !s.working && !s.polling {
        return (Gate::Check, Some(Reason::Tool));
    }
    // OSC title strings are not a protocol. Only an explicit busy label is a veto; no
    // title (including an apparently idle title) is accepted as proof of readiness.
    let busy_title = matches!(s.title, "Claude Code — Working" | "Claude Code — Running");
    // An input at rest with no working line is no running turn, whatever the transcript's last
    // record says (interrupted before any answer, the prompt is its last record for good).
    let active = s.fresh && s.phase == Some(ChatPhase::Active) && !s.resting;
    if s.working || s.pending_for.is_some() || busy_title || active {
        return (Gate::Running, None);
    }
    if s.fresh && s.phase == Some(ChatPhase::EndTurn) && s.quiet_for >= QUIET && s.bracketed && !s.alternate {
        (Gate::Ready, None)
    } else {
        (Gate::Check, None)
    }
}

/// A closed drawer's terminal grown for a tall permission prompt (`Chat::make_room`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Room {
    to: (usize, usize),
    at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Drawer {
    #[default]
    Closed,
    Manual,
    Auto(Reason),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    #[default]
    Tasks,
    Agents,
    Shells,
    Files,
    Outputs,
}

#[derive(Debug, PartialEq, Eq)]
enum Chip {
    Path(PathBuf),
    Clipboard(clipboard::Picture),
    Loading(clipboard::LoadingPicture),
    PictureFailed,
}

impl Chip {
    fn picture(&self) -> Option<&clipboard::Picture> {
        match self {
            Self::Clipboard(picture) => Some(picture),
            _ => None,
        }
    }

    fn picture_bytes(&self) -> Option<usize> {
        match self {
            Self::Clipboard(picture) => Some(picture.bytes()),
            Self::Loading(picture) => Some(picture.bytes),
            Self::PictureFailed => Some(0),
            Self::Path(_) => None,
        }
    }
}

/// An in-place handover's own `/clear`, as its step hands it to the gate (for that one call):
/// the job it belongs to and, for an automatic one, the old session's transcript as the saved
/// summary saw it. The gate keeps it with that write (never with the line's text) and checks it
/// in the same tick as each write that could run the command: typing the line, and its Enter.
/// It holds only while that same job still waits for its `/clear` (Clear or Follow) and the
/// summary still covers the session. A guarded `/clear` is never deferred to the gate's own
/// later tick; a failed check writes nothing more and takes a typed line back off.
#[derive(Clone)]
pub(crate) struct ClearGuard {
    pub job: u64,
    pub basis: Option<(std::path::PathBuf, crate::auto_handover::Stamp)>,
    pub compact_in_place: bool,
}

impl ClearGuard {
    /// Its own job still waits for this `/clear`. `job`: the tab's in-place job now, if any.
    pub(super) fn waits(&self, job: Option<(u64, crate::handover_in_place::Stage)>) -> bool {
        use crate::handover_in_place::Stage;
        job.is_some_and(|(token, stage)| token == self.job && matches!(stage, Stage::Clear | Stage::Follow))
    }

    /// `job`: the tab's in-place job now, if any (its token and stage).
    pub(super) fn holds(&self, job: Option<(u64, crate::handover_in_place::Stage)>) -> bool {
        self.waits(job) && self.cover() == crate::auto_handover::Cover::Yes
    }

    /// Its own job still waits, and the session's transcript ends in a record still being
    /// written: not a change yet, so this `/clear` is neither entered nor given up now.
    pub(super) fn unsettled(&self, job: Option<(u64, crate::handover_in_place::Stage)>) -> bool {
        self.waits(job) && self.cover() == crate::auto_handover::Cover::Unsettled
    }

    /// What the session's transcript is to the summary this `/clear` is guarded by.
    pub(super) fn cover(&self) -> crate::auto_handover::Cover {
        let cover = |(file, stamp): &(std::path::PathBuf, _)| crate::auto_handover::coverage(file, *stamp);
        self.basis.as_ref().map_or(crate::auto_handover::Cover::Yes, cover)
    }
}

/// The handover's own `/clear` in the gate's hands, from its keys until the gate records what
/// became of it (taken, withdrawn, left, or interrupted with nothing in flight). Chat is locked
/// meanwhile, so whatever the gate records then is about this `/clear`.
pub(crate) struct JobClear {
    pub guard: ClearGuard,
    /// When its keys went: input of the user's after this withholds its Enter.
    pub typed: Instant,
    /// Its Enter could not be written: the line is being taken back off the input.
    pub enter_failed: bool,
    /// Its Enter was written (Claude Code may still read it and run /clear).
    pub entered: bool,
}

#[derive(Default)]
pub struct Chat {
    pub enabled: bool,
    /// The handover's own `/clear` while the gate has it (`JobClear`).
    pub(crate) job_clear: Option<JobClear>,
    /// Set by an in-place handover's step for its own `/clear` call only (`ClearGuard`).
    pub(crate) clear_guard: Option<ClearGuard>,
    /// The gate withheld or could not enter a guarded `/clear`: why, for the handover's step.
    pub(crate) clear_withheld: Option<&'static str>,
    pub(crate) identity_unverified: bool,
    /// The live record pinned a session whose transcript Claude Code has not written yet.
    pub(crate) awaiting_transcript: bool,
    /// A message went from Chat while awaiting; later sends wait for that transcript.
    pub(super) first_sent: bool,
    /// The exact saved file an in-place handover just asked its new session to read.
    handover_read: Option<in_place::FirstRead>,
    /// The tab was started with Claude Code's classic renderer (Settings).
    pub(crate) classic_renderer: bool,
    /// Settings › Chat › "Answer menus from the chat" is off: no card for the CLI's menus,
    /// pickers or permission prompts; they stay in the terminal.
    pub(crate) menus_off: bool,
    question: question::Card,
    /// The part of the terminal screen Chat cannot read, shown in the conversation.
    terminal_card: terminal_card::Card,
    screen_context: screen_context::Context,
    mode_step: Option<submission::mode::ModeStep>,
    /// An effort level being set for this session in Claude Code's `/effort` panel.
    effort_step: Option<submission::effort_step::EffortStep>,
    /// User requests waiting for their turn at the terminal send gate.
    outbox: submission::order::Outbox,
    /// The permission mode as the screen last showed it.
    mode_shown: Option<&'static str>,
    /// The first mode the screen showed for this process: what a resumed one starts in too.
    launch_mode: Option<&'static str>,
    /// A sleeping tab whose wake keeps failing (`tab_memory`): the notice says so and offers a way out.
    pub(crate) wake_note: Option<WakeNote>,
    drawer: Drawer,
    /// The closed drawer's terminal got more rows for the permission prompt on the screen
    /// (`question::prompt`): the size it got, and when.
    room: Option<Room>,
    drawer_height: Option<f32>,
    resizing: Option<(f32, f32)>,
    drawer_focus: bool,
    /// The drawer was just opened, and the key that did it may still be down (`drops_held_key`).
    drawer_key_held: bool,
    /// A panel command typed with the drawer open (`shortcuts::prepare_slash`): the keyboard goes
    /// to the drawer only once the command was entered, as the gate writes only while Chat has it.
    focus_after_command: bool,
    /// The pane the user picked for the drawer of a split tab (`drawer_panes`): 0, Claude's own,
    /// unless they picked a shell. Read through `Chat::drawer_pane`, which says when it counts.
    drawer_pick: crate::panes::PaneId,
    /// A shell shown in the drawer, scrolled sideways by the user: its first column shown. None
    /// follows the cursor.
    drawer_scroll_x: Option<usize>,
    /// When a key last went to a shell shown in the drawer: the keyboard then does not go to
    /// Claude's terminal by itself, where the next key meant for the shell would land.
    shell_typed_at: Option<Instant>,
    /// Claude Code took the drawer back from a shell that had the keyboard: what the user types
    /// next was meant for the shell, so no part of Chat takes a key, a text or a paste until they
    /// click (review F6, 2026-12-01). True once a key was swallowed: the composer says why.
    shell_keys_held: Option<bool>,
    /// When a key last went to the message box: the terminal does not take the keyboard from
    /// someone typing there.
    typed_at: Option<Instant>,
    /// The conversation has a selection (set each tick from the pane): Ctrl+C is meant for it, so
    /// the terminal does not take the keyboard by itself.
    selection: bool,
    reason: Option<Reason>,
    suppressed: Option<Reason>,
    /// The Details panel is closed: by the user's own choice, else because it has no section.
    side_hidden: bool,
    /// The user opened (`true`) or closed the panel: it then stays so, whatever it has to show.
    side_choice: Option<bool>,
    side: Side,
    /// The user clicked a tab (or the Shells chip): until then the panel shows the first tab that
    /// has something, not an empty Tasks page (review of 2026-12-01, F47).
    side_picked: bool,
    /// The panel was asked for by a chip (Shells) below the width that has room for it: it then
    /// stays whichever tab is shown, until the user closes it (review of 2026-12-01, F48).
    side_reveal: bool,
    pub(super) details: side::Details,
    shell_count: usize,
    editor: ComposerEditor,
    editor_drag: bool,
    /// The word a double click took: a drag from it goes by whole words.
    editor_words: Option<std::ops::Range<usize>>,
    chips: Vec<Chip>,
    chip_page: usize,
    /// The draft was sent since the last frame (`Ui::sent`).
    just_sent: bool,
    /// The box is over a subagent's conversation, and sends to that agent: a long paste stays
    /// text there (no cards; `question::agent_send`).
    pub(super) agent_box: bool,
    /// Messages sent with cards whose transcript record is not read yet (`pasted.rs`).
    pastes_pending: Vec<pasted::SentPastes>,
    paste_send_id: u64,
    paste_terminal_offset: Option<(u64, u64)>,
    /// Their records, paired with the transcript's prompts: the offset and the pasted ranges,
    /// for the caller to keep (`claude_switch_core::pastes::Records`).
    pastes_paired: Vec<(u64, Vec<std::ops::Range<usize>>)>,
    /// The draft is a command for Claude Code's shell mode (`!`, `shell.rs`).
    shell_mode: bool,
    recall: recall::Recall,
    error: Option<&'static str>,
    retry: Option<Intent>,
    queue: Option<Queue>,
    /// Messages sent into a running turn that Claude Code keeps in its queue, until the
    /// transcript shows them handed in (`queued.rs`), and when Send now's keys went.
    queued: Vec<queued::Queued>,
    /// The last messages entered into a running turn, kept after the transcript shows them: a
    /// goal asks where one's Enter went (`queued::Entered`).
    entered: queued::Entries,
    send_now: Option<Instant>,
    /// What the last refused Send now said, which its next success takes back.
    send_now_refused: Option<&'static str>,
    /// A JSON tab's queued messages (`stream::sync_queued`), whether its version offers Send now,
    /// and the uuids of the bubbles the last frame drew: a click acts on what it showed.
    pub(crate) stream_queued: Vec<queued::StreamQueued>,
    pub(crate) stream_send_now: bool,
    pub(crate) queued_painted: Vec<String>,
    image_wait: Option<ImageWait>,
    clipboard_offer: Option<ClipboardOffer>,
    clipboard_restore: clipboard::RestoreReport,
    clipboard_wake: Option<super::Wake>,
    staging: submission::Staging,
    /// What the row over the toolbar shows for the tab's goal (`goal`), as last laid out.
    goal_line: Option<goal::Line>,
    /// The next message sent is one Chat sends by itself (a goal's reminder): Enter goes only
    /// once the CLI's input line shows it. Taken by the send.
    echo_first: bool,
    /// A Switch message that reports to no goal: its session and whether open jobs hold its Enter.
    own_paste: Option<(String, bool)>,
    /// The tab runs with Claude Code's own compaction while automatic handover is on (it started
    /// before the setting was): said once in the composer until dismissed (`auto_handover`).
    pub unwatched: bool,
    /// The draft's rows the box was last laid out for, and what the last full frame drew the box
    /// with: a field-only frame draws when both still hold (`paint::draw_chat_field`).
    laid_lines: usize,
    field_look: Option<composer::FieldLook>,
    commands: commands::Picker,
    popups: popups::Popups,
    cli_report: submission::CliReport,
    output_epoch: u64,
    /// What the terminal's agent list was last read at (`question::sync_listed`): the terminal's
    /// change count, the output epoch and the agents' names. While they hold, it is not read again.
    listed_read: Option<(u64, u64, u64)>,
    /// Tests: how many times the agent list was read.
    #[cfg(test)]
    pub(super) list_reads: usize,
    sample: Option<(u64, Option<(u64, ChatPhase)>)>,
    fresh: bool,
    require_prompt: Option<Option<u64>>,
    input_floor: Option<u64>,
    /// The floor for the next reader's records, kept across its first reset (after a follow).
    next_floor: Option<u64>,
    stopped: Option<(u64, u64)>,
    pending: Option<(u64, Instant)>,
    /// The transcript's pending call that the screen showed to be over: while it was the pending
    /// one, the CLI's input was idle (`settle`). A call cut off by an Esc or by the end of the
    /// program has no result in the transcript until Claude Code writes one, which for a session
    /// that ended mid-call is only with the next prompt after it is resumed (2.1.332).
    call_over: Option<u64>,
    bell: bool,
    slash: bool,
    last_output: Option<Instant>,
    /// A digest of the rows down to the input box at the last output (`output_on`).
    drawn: Option<u64>,
    /// When the terminal last got input from the user or from Chat.
    last_input: Option<Instant>,
    last_terminal_input: Option<Instant>,
    /// The `/rename` line a composer notice says is left on Claude Code's input (`rename`): the
    /// notice goes once the input at rest no longer shows it.
    rename_left: Option<String>,
    handover_rename: Option<rename::AwaitReply>,
    /// When this tab last saved a screen report (`screen_report`).
    last_report: Option<Instant>,
    /// A message or command Chat submitted: the output it was written after, and when.
    sent: Option<(u64, Instant)>,
    last_gate: Option<Gate>,
    /// What Claude Code itself says it does, asked before Chat says it may be waiting.
    cli_state: cli_state::CliState,
    // A stale busy title can still block submission after the turn has stopped.
    resting_at_gate: bool,
    /// The tick's gate decision, made once by the tick (`progress_chat_tabs`) and reused by the
    /// submission's steps of the same tick while nothing they did could change it
    /// (`advance_submission_in_tab`); `None` outside that.
    tick_decision: Option<(Gate, Option<Reason>)>,
    pub(crate) layout_notice: Option<(&'static str, Instant)>,
    pub(crate) mcp_warning: Option<&'static str>,
    /// The reason a stream initialize reply was refused, kept after the process ends.
    json_refusal: Option<String>,
    /// A stream tab's gate, from its session (`stream::drain`); `decision` answers with it and
    /// reads no screen. `None` for every other tab.
    pub(crate) stream_gate: Option<(Gate, Option<Reason>)>,
    /// The turn the composer's Stop was last drawn for: its click stops that turn only.
    stop_turn: Option<crate::view::working::Turn>,
    demo: bool,
    demo_progress: bool,
    #[cfg(test)]
    writes: Vec<Vec<u8>>,
    #[cfg(test)]
    fail_enter_once: bool,
    #[cfg(test)]
    fail_paste_once: bool,
    #[cfg(test)]
    fail_clipboard_backup: bool,
    #[cfg(test)]
    picture_lease_busy: bool,
    #[cfg(test)]
    handoff_tasks: std::collections::VecDeque<clipboard::worker::Task<clipboard::PreparedPicture>>,
    #[cfg(test)]
    fail_clear_once: bool,
    /// A test's tab: gated like a real one (not the demo), with its writes only recorded.
    #[cfg(test)]
    pub(super) scripted: bool,
    layout: Layout,
    /// The height the notice bar last measured at the box's width, 0 without a notice; the layout
    /// reserves it (`draw_chat_with` measures, the next layout takes it).
    notice_h: f32,
}

impl Chat {
    pub(super) fn focused_drawer(&self) -> bool {
        self.drawer_focus && self.drawer != Drawer::Closed
    }

    pub(super) fn control_has_keys(&self) -> bool {
        self.enabled
            && (self.focused_drawer()
                || self.question.focus
                || self.question.focus_target.is_some()
                || self.commands.open
                || self.popups.open.is_some())
    }

    /// Moves a live composer to a replacement pane, including pictures omitted from disk drafts.
    pub(crate) fn take_composer_from(&mut self, previous: &mut Chat) {
        self.editor = std::mem::take(&mut previous.editor);
        self.chips = std::mem::take(&mut previous.chips);
        self.shell_mode = previous.shell_mode;
        self.outbox.take_unsent_from(&mut previous.outbox);
    }

    #[cfg(test)]
    pub(crate) fn add_test_picture(&mut self) {
        self.chips.push(Chip::Clipboard(clipboard::Picture::sample_png(255)));
    }

    pub(super) fn set_clipboard_wake(&mut self, wake: super::Wake) {
        self.clipboard_wake = Some(wake);
    }
}

/// What the message box holds that the user has not sent, as the saved tabs keep it: the text,
/// the attached files (pictures from the clipboard live in memory only and are not kept) and
/// whether the box is in shell mode. A queued send is kept as this draft text, never as a send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub text: String,
    pub files: Vec<PathBuf>,
    pub shell: bool,
    /// The drafts and commands still waiting apart for the box (queued behind an effort, or
    /// returned unsent when that queue did not go): each kept separate, in order, never joined
    /// into the box's text (review D4, 2026-12-03). Their own `unsent` is always empty.
    pub unsent: Vec<Draft>,
}

impl Chat {
    /// The drawer's height as the user last dragged it in this tab.
    pub fn drawer_height(&self) -> Option<f32> {
        self.drawer_height
    }

    /// The box's draft, when it holds one.
    pub fn draft(&self) -> Option<Draft> {
        let files: Vec<PathBuf> = self
            .chips
            .iter()
            .filter_map(|chip| match chip {
                Chip::Path(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        // A card's paste goes back where its mark stands: a draft saves text and files only.
        let text = self.draft_text();
        let unsent = self.outbox.unsent();
        let some = !text.is_empty() || !files.is_empty() || self.shell_mode || !unsent.is_empty();
        some.then_some(Draft { text, files, shell: self.shell_mode, unsent })
    }

    /// The box holds a picture that only lives in memory (pasted, or still loading): a [`Draft`]
    /// does not carry it, so ending the pane would lose it (review F11).
    pub fn holds_pictures(&self) -> bool {
        self.chips.iter().any(|chip| matches!(chip, Chip::Clipboard(_) | Chip::Loading(_)))
            || self.outbox.holds_pictures()
    }

    /// The CLI's screen shows a permission mode other than the one it started in (plan, accept edits ...):
    /// it lives only in the process, and a resumed one starts in the launch's mode (review F23).
    pub fn mode_changed_on(&self, screen: &mdshared_term::Screen) -> bool {
        question::screens::mode(screen).is_some_and(|mode| self.launch_mode != Some(mode))
    }

    /// Claude Code's own Ultracode is on in this tab's session, as its screen last said
    /// (`submission::report`; the effort menu switches it with `/effort ultracode`).
    pub(super) fn ultracode_on(&self) -> bool {
        self.cli_report.ultracode == Some(true)
    }

    /// Puts a saved draft back into an empty box. It is only shown there: nothing is queued or
    /// sent, and the user sends it, or not, as any draft.
    pub fn restore_draft(&mut self, draft: Draft) -> bool {
        if !self.editor.text.is_empty() || self.has_draft() || self.locked() {
            return false;
        }
        let Draft { text, files, shell, mut unsent } = draft;
        // Only drafts waiting apart: the first comes into the empty box, the rest wait.
        let draft = if text.is_empty() && files.is_empty() && !shell && !unsent.is_empty() {
            unsent.remove(0)
        } else {
            Draft { text, files, shell, unsent: Vec::new() }
        };
        self.outbox.restore_unsent(unsent);
        self.editor.set(draft.text);
        let end = self.editor.text.len();
        self.editor.move_to(end, false);
        self.chips = draft.files.into_iter().map(Chip::Path).collect();
        self.chip_page = 0;
        self.shell_mode = draft.shell;
        true
    }

    /// Adds a saved draft after what the box holds (a blank line between the texts, its files
    /// beside the attached ones). False, with the box untouched, when it cannot take it: a send is
    /// under way, or the box is in shell mode, where more text would change a command.
    pub fn append_draft(&mut self, draft: Draft) -> bool {
        if self.locked() || self.shell_mode {
            return false;
        }
        if self.editor.text.is_empty() && !self.has_draft() {
            self.restore_draft(draft);
            return true;
        }
        if draft.shell {
            return false;
        }
        // Drafts waiting apart stay apart, behind any already waiting.
        self.outbox.restore_unsent(draft.unsent);
        let end = self.editor.text.len();
        if draft.text.is_empty() {
            self.editor.move_to(end, false);
        } else {
            self.recall.end();
            let suffix = if end == 0 { draft.text } else { format!("\n\n{}", draft.text) };
            self.editor.swap(end..end, &suffix);
        }
        self.chips.extend(draft.files.into_iter().map(Chip::Path));
        true
    }
}

impl Chat {
    pub fn demo() -> Self {
        Self { enabled: true, demo: true, ..Self::default() }
    }

    pub(super) fn seed_permission_demo(&mut self) {
        self.editor.set("Keep this draft until I confirm.".into());
        self.react(Some(Reason::Permission));
    }

    /// Tests: the CLI drew something new, whatever the screen holds.
    #[cfg(test)]
    pub fn output(&mut self, now: Instant, output: bool, bell: bool) {
        if output {
            self.last_output = Some(now);
            self.output_epoch = self.output_epoch.wrapping_add(1);
        }
        if bell {
            self.bell = true;
            self.suppressed = None;
        }
    }

    /// Output from the terminal, as it changed `screen`: every output is newer output (the epoch),
    /// but only a change of what is drawn down to the input box is activity (`last_output`, which
    /// `quiet` waits on). The rows under it redraw by themselves while the CLI is at rest. `rows`
    /// says whether any row of the screen changed: output that changed none (Claude Code's spinner
    /// in the title, a query) cannot change the digest, and the screen is not read for it.
    pub fn output_rows(&mut self, now: Instant, output: bool, rows: bool, bell: bool, screen: &mdshared_term::Screen) {
        if output {
            self.output_epoch = self.output_epoch.wrapping_add(1);
            if rows {
                let digest = submission::screen::activity_digest(screen);
                if self.drawn != Some(digest) {
                    self.drawn = Some(digest);
                    self.last_output = Some(now);
                }
            }
        }
        if bell {
            self.bell = true;
            self.suppressed = None;
        }
    }

    /// [`Chat::output_rows`] for output that may have changed any row.
    #[cfg(test)]
    pub fn output_on(&mut self, now: Instant, output: bool, bell: bool, screen: &mdshared_term::Screen) {
        self.output_rows(now, output, true, bell, screen);
    }

    pub(super) fn invalidate(&mut self, info: &ChatInfo) {
        self.fresh = false;
        self.require_prompt = Some(info.prompt);
    }

    pub(super) fn invalidate_input(&mut self, info: &ChatInfo, end: Option<u64>) {
        self.last_terminal_input = Some(Instant::now());
        question::disarm_handover_read(self, "the user sent terminal input");
        // The handover's /clear not entered yet is let go of: say that the user's typing stopped
        // it (their own Enter may have run it), not that Claude Code refused it.
        let terminal = self.job_clear_terminal_reason();
        self.interrupt_submission();
        if let Some(why) = terminal {
            self.clear_withheld = Some(why);
        }
        // Keys typed in the terminal may have picked another agent or gone back to main: what Chat
        // picked is no longer known (sends then go by what the screen shows).
        self.question.cli_agent = None;
        self.watermark_input(info, end);
    }

    /// As [`Chat::invalidate_input`], for a mouse report that cannot type or pick anything by
    /// itself: card key sequences in flight go on, each re-checking the screen before its key.
    pub(super) fn invalidate_pointer_input(&mut self, info: &ChatInfo, end: Option<u64>) {
        self.interrupt_staging_for_pointer(std::time::Instant::now());
        self.watermark_input(info, end);
    }

    /// The keyboard leaves the terminal drawer (a handover starting here takes Chat's side).
    pub(crate) fn release_drawer_focus(&mut self) {
        self.drawer_focus = false;
    }

    /// The keyboard is in the terminal drawer: the gate writes nothing meanwhile.
    pub(crate) fn drawer_has_keyboard(&self) -> bool {
        self.drawer_focus
    }

    /// The user typed in the terminal or the composer sent keys after `at`.
    pub(super) fn input_since(&self, at: Instant) -> bool {
        self.last_terminal_input.is_some_and(|t| t > at) || self.last_input.is_some_and(|t| t > at)
    }

    /// A key went to the CLI that leaves the turn as it is.
    pub(super) fn note_input(&mut self) {
        self.last_input = Some(Instant::now());
    }

    pub(super) fn watermark_input(&mut self, info: &ChatInfo, end: Option<u64>) {
        if let Some(wait) = &mut self.handover_rename {
            wait.close_before_input(end);
        }
        self.invalidate(info);
        self.input_floor = Some(end.unwrap_or(u64::MAX));
        self.last_input = Some(Instant::now());
    }

    /// The tab has no program behind it and is not the demo: a test drives its screen.
    pub(super) fn scripted(&self) -> bool {
        #[cfg(test)]
        return self.scripted;
        #[cfg(not(test))]
        false
    }

    /// What the screen shows is newer than the last input: the CLI had time to react to a key
    /// (it may show nothing for one), and a message Chat submitted has shown (the input emptied,
    /// the working line appeared) or is long overdue.
    fn settled(&self, now: Instant) -> bool {
        let shown =
            |(epoch, at): (u64, Instant)| self.output_epoch != epoch || now.saturating_duration_since(at) >= SENT_WAIT;
        self.sent.is_none_or(shown) && self.last_input.is_none_or(|at| now.saturating_duration_since(at) >= QUIET)
    }

    /// The screen shows the CLI's input idle: a visibly empty prompt under the cursor, no working
    /// line, no menu or permission prompt, quiet since the last output and input.
    pub(crate) fn screen_idle(&self, term: &crate::term::Term, now: Instant) -> bool {
        !self.demo
            && self.settled(now)
            && !term.screen.modes().alt_screen
            && submission::screen::editor_cursor(&term.screen, false)
            && submission::screen::idle_slash_prompt(&term.screen, self.quiet(now))
    }

    /// The screen shows the CLI's input at rest, empty or holding text: under the cursor, quiet
    /// since the last output and input, with no working line.
    pub(crate) fn screen_resting(&self, term: &crate::term::Term, now: Instant) -> bool {
        !self.demo
            && self.settled(now)
            && self.quiet(now)
            && !term.screen.modes().alt_screen
            && submission::screen::editor_cursor(&term.screen, false)
            && !submission::screen::working(&term.screen)
            && (submission::screen::prompt(&term.screen).is_some()
                || submission::screen::shows_some_input(&term.screen))
    }

    /// An idle input ends what was noted about the screen before it: a bell asked for nothing that
    /// is still there, the last message was not put back on the input, and a call the transcript
    /// has shown pending for a moment is over (a call that runs shows the working line, and one
    /// that asks for permission has no input box). A working line (`working`) starts anew: what
    /// pends then is the running turn's. So does anything that wants an answer (`asks`,
    /// [`Chat::screen_asks`]): the call has to be seen over again at the idle input after it.
    pub(super) fn settle(&mut self, idle: bool, working: bool, asks: bool, now: Instant) {
        if working || asks {
            self.call_over = None;
        }
        if idle {
            self.bell = false;
            self.sent = None;
            self.forget_sent();
            if !asks
                && let Some((call, since)) = self.pending
                && now.saturating_duration_since(since) >= QUIET
            {
                self.call_over = Some(call);
            }
        }
    }

    /// The screen shows something that wants an answer: a permission prompt, a question, a menu
    /// or the "Recently blocked" list, as the screen has it or as Chat's card shows it.
    pub(super) fn screen_asks(&self, screen: &mdshared_term::Screen) -> bool {
        crate::attention::screen_permission_prompt(screen)
            || question::screens::permission_like(screen)
            || question::screens::form_waits(screen)
            || submission::screen::menu(screen)
            || self.question.menu.is_some()
            || self.question.blocked_shown()
    }

    /// The call the transcript shows pending, unless the screen showed it to be over
    /// ([`Chat::settle`]) and still shows the CLI's input box with no working line: a permission
    /// prompt, a menu, a question or the alternate screen in its place, or a turn working, and
    /// the transcript's word counts again.
    pub(super) fn pending_call(&self, info: &ChatInfo, screen: &mdshared_term::Screen) -> Option<u64> {
        info.pending.filter(|call| !(self.call_over == Some(*call) && submission::screen::at_input(screen)))
    }

    /// The transcript's pending call is the one the idle input showed to be over, whatever the
    /// screen shows this instant. For the steps between a paste and its Enter, which have their
    /// own checks of the screen: one frame caught half drawn must not end them.
    pub(super) fn noted_over(&self, info: &ChatInfo) -> bool {
        info.pending.is_some() && self.call_over == info.pending
    }

    /// The transcript's pending call is over, as the screen showed ([`Chat::pending_call`]).
    pub(super) fn call_is_over(&self, info: &ChatInfo, screen: &mdshared_term::Screen) -> bool {
        info.pending.is_some() && self.pending_call(info, screen).is_none()
    }

    /// For a tab that shows the terminal (Chat off) while a goal watches it: what the gate's stages
    /// would do about a bell, without touching the drawer. An idle input lets it go, and a bell
    /// noted as the reason is let go by the next record, as [`observe`](Self::observe) does.
    pub(super) fn settle_hidden(&mut self, info: &ChatInfo, term: &crate::term::Term, title: &str, now: Instant) {
        let idle = self.screen_idle(term, now);
        let asks = self.screen_asks(&term.screen);
        self.settle(idle, submission::screen::working(&term.screen), asks, now);
        let (_, reason) = self.decision(info, term, title, now);
        match reason {
            Some(Reason::Bell) => self.reason = Some(Reason::Bell),
            _ if self.reason == Some(Reason::Bell) => self.reason = None,
            _ => {}
        }
    }

    /// When the screen's rest could next change what Chat says: the end of the quiet time after
    /// the last output or input, and of the silence that makes a turn look stuck.
    pub(super) fn next_settle(&self, now: Instant) -> Option<Instant> {
        let after = |at: Option<Instant>, time: Duration| at.map(|at| at + time).filter(|at| *at > now);
        [
            after(self.last_output, QUIET),
            after(self.last_input, QUIET),
            after(self.last_output, TOOL_WAIT),
            // A pending call counts as over at an idle input once it has been known this long.
            after(self.pending.map(|(_, since)| since), QUIET),
        ]
        .into_iter()
        .chain(self.cli_state.deadline(self.last_output).map(|at| at.filter(|at| *at > now)))
        .flatten()
        .min()
    }

    /// Chat wrote Enter after a message or command.
    pub(super) fn note_sent(&mut self) {
        self.sent = Some((self.output_epoch, Instant::now()));
    }

    fn observe(&mut self, info: &ChatInfo, now: Instant) {
        let sample = (info.generation, info.latest);
        if self.sample != Some(sample) {
            match self.sample {
                Some((generation, prior))
                    if generation == sample.0 && sample.1.map(|(at, _)| at) > prior.map(|(at, _)| at) =>
                {
                    if self.require_prompt.is_some_and(|old| info.prompt > old)
                        && self.input_floor.is_none_or(|floor| info.prompt.is_some_and(|p| p >= floor))
                    {
                        self.require_prompt = None;
                        self.input_floor = None;
                    }
                    self.fresh = self.require_prompt.is_none();
                    if self.reason == Some(Reason::Bell) || self.suppressed == Some(Reason::Bell) {
                        self.bell = false;
                    }
                    if self.require_prompt.is_none() {
                        self.slash = false;
                    }
                    self.suppressed = None;
                }
                _ => {
                    self.fresh = false;
                    self.require_prompt = Some(info.prompt);
                    self.pending = None;
                    // Another transcript, or this one read again: its offsets are not the same calls.
                    self.call_over = None;
                    self.input_floor = self.next_floor.take();
                }
            }
            self.sample = Some(sample);
        }
        if self.pending.map(|(id, _)| id) != info.pending {
            self.pending = info.pending.map(|id| (id, if self.demo { now - TOOL_WAIT } else { now }));
            if self.demo && self.last_output.is_none() {
                self.last_output = Some(now - QUIET);
            }
            if self.suppressed == Some(Reason::Tool) {
                self.suppressed = None;
            }
        }
        if self.call_over.is_some() && self.call_over != info.pending {
            self.call_over = None;
        }
    }

    fn decision(&self, info: &ChatInfo, term: &crate::term::Term, title: &str, now: Instant) -> (Gate, Option<Reason>) {
        #[cfg(test)]
        DECISIONS.with(|n| n.set(n.get() + 1));
        self.decide(info, term, title, now)
    }

    /// [`Self::decision`], or the tick's own when it still stands (`tick_decision`). In tests the
    /// kept one is checked against a fresh one every time.
    fn tick_decision(
        &self,
        info: &ChatInfo,
        term: &crate::term::Term,
        title: &str,
        now: Instant,
    ) -> (Gate, Option<Reason>) {
        match self.tick_decision {
            Some(kept) => {
                #[cfg(test)]
                if CHECK_KEPT.with(std::cell::Cell::get) {
                    assert_eq!(kept, self.decide(info, term, title, now), "the tick's decision went stale");
                }
                kept
            }
            None => self.decision(info, term, title, now),
        }
    }

    fn decide(&self, info: &ChatInfo, term: &crate::term::Term, title: &str, now: Instant) -> (Gate, Option<Reason>) {
        if let Some(gate) = self.stream_gate {
            return gate;
        }
        let modes = term.screen.modes();
        if self.identity_unverified {
            return (Gate::Check, Some(Reason::Identity));
        }
        if term.ended.is_some() || !self.demo && !self.scripted() && !term.running() {
            return (Gate::Ended, Some(Reason::Ended));
        }
        // This menu owns Enter and Esc even with a normal-looking input box underneath, or
        // while the transcript reports a running turn. Stop must not act on that turn here.
        if let Some(seen) = question::screens::blocked_seen(&term.screen) {
            return (Gate::Check, Some(Reason::blocked(seen)));
        }
        // The retry prompt sits above what looks like an idle input. A queued draft or
        // automatic write must not go past it, even if cards are turned off.
        if run_anyway_waits(&term.screen) {
            let reason = if self.question.retry_shown() { Reason::Approval } else { Reason::Permission };
            return (Gate::Check, Some(reason));
        }
        // A question card answers its own menu, whatever its words.
        let question_card =
            info.pending.is_some() && self.question.answerable == info.pending && !self.question.approval;
        let permission = crate::attention::screen_permission_prompt(&term.screen);
        if !permission {
            if self.question.menu.as_ref().is_some_and(|menu| menu.question) {
                return (Gate::Check, Some(Reason::Question));
            }
            if question::screens::form_waits(&term.screen) {
                return (Gate::Check, Some(if question_card { Reason::Question } else { Reason::QuestionTerminal }));
            }
        }
        if permission || !question_card && question::screens::permission_like(&term.screen) {
            // The card answers it: the pending call's own card when the prompt names that call,
            // else the card that shows the prompt as the screen has it. The terminal only for a
            // prompt Chat cannot read whole.
            let card = info.pending.is_some() && self.question.approval && self.question.answerable == info.pending;
            let card = card || self.question.prompt_answers() && permission;
            // A prompt taller than the closed drawer's terminal: the terminal has just got more
            // rows, and Claude Code draws it again whole in a moment. The drawer stays closed.
            let card = card || permission && self.question.prompt_cut() && self.making_room(now);
            return (Gate::Check, Some(if card { Reason::Approval } else { Reason::Permission }));
        }
        if self.demo
            && self.demo_progress
            && !self.bell
            && !self.slash
            && info.pending.is_none()
            && !(self.fresh && info.latest.is_some_and(|(_, phase)| phase == ChatPhase::Active))
        {
            return (Gate::Ready, None);
        }
        // No transcript yet, so no turn has started and no old completion can mislead. The
        // composer still needs a quiet, visibly empty prompt (`submission::blocked`).
        let first = self.first_send_open(info);
        // A call the screen showed to be over waits for nothing.
        let pending = self.pending_call(info, &term.screen);
        let polling = info.polling && input_box_shown(&term.screen);
        let mut decision = assess(Signals {
            phase: if first { Some(ChatPhase::EndTurn) } else { info.latest.map(|(_, phase)| phase) },
            fresh: self.fresh || first,
            pending_for: pending.map(|id| {
                self.pending
                    .filter(|(known, _)| *known == id)
                    .map_or(Duration::ZERO, |(_, at)| now.saturating_duration_since(at))
            }),
            quiet_for: self.last_output.map_or(Duration::ZERO, |at| now.saturating_duration_since(at)),
            title,
            bell: self.bell,
            slash: self.slash,
            ended: false,
            bracketed: modes.bracketed_paste,
            alternate: modes.alt_screen,
            idle: self.screen_idle(term, now),
            working: !self.demo && submission::screen::working(&term.screen),
            typed: self.demo || submission::screen::prompt(&term.screen).is_some_and(|text| !text.is_empty()),
            resting: self.screen_resting(term, now),
            polling,
        });
        if self.reason == Some(Reason::Tool)
            && self.pending.is_some()
            && !polling
            && !self.call_is_over(info, &term.screen)
            && decision.1.is_none()
            && decision.0 != Gate::Ready
            && !(!self.demo && submission::screen::working(&term.screen))
        {
            decision = (Gate::Check, Some(Reason::Tool));
        }
        // The card answers it: the same refusal, without sending the user to the terminal.
        if decision.1 == Some(Reason::Tool) && info.pending.is_some() && self.question.answerable == info.pending {
            decision.1 = Some(if self.question.approval { Reason::Approval } else { Reason::Question });
        }
        // Only a guess: Claude Code says it is busy, or is being asked.
        let said = self.reason == Some(Reason::Tool);
        if decision.1 == Some(Reason::Tool) && self.cli_state.overrules(self.last_output, said, now) {
            decision = (Gate::Running, None);
        }
        // A CLI menu shows as a card: nothing is sent past it and the drawer stays closed.
        if (self.question.menu.is_some() || self.question.blocked_shown())
            && decision.0 != Gate::Ended
            && decision.1.is_none_or(|r| matches!(r, Reason::Slash | Reason::Tool | Reason::Bell))
        {
            decision = (Gate::Check, Some(Reason::Menu));
        }
        decision
    }

    /// The first message of a new chat may go before its transcript exists.
    fn first_send_open(&self, info: &ChatInfo) -> bool {
        self.awaiting_transcript && !self.first_sent && info.latest.is_none() && info.pending.is_none()
    }

    /// The tab now follows another session of the same process: nothing staged carries over.
    /// `end` is the followed transcript's length then: only records after it count as new.
    pub(super) fn followed(&mut self, info: &ChatInfo, end: u64) {
        question::disarm_handover_read(self, "the tab followed another session");
        // Another session's agents: its model has not read the list yet.
        self.listed_read = None;
        self.cli_state.forget();
        self.interrupt_submission();
        self.forget_queued();
        // Messages entered into the old session's turns: their offsets are another file's.
        self.forget_entered();
        self.pastes_pending.clear();
        self.paste_terminal_offset = None;
        self.screen_context = screen_context::Context::default();
        self.first_sent = false;
        self.stopped = None;
        self.pending = None;
        self.call_over = None;
        self.watermark_input(info, Some(end));
        self.next_floor = Some(end);
        self.keep_side();
    }

    /// The Details panel stays as the user left it when the tab follows another session (an
    /// in-place handover's `/clear`): open on the same tab, rather than closed because the new
    /// session has nothing to list yet (owner, 2026-12-04). Held open only when it was laid out
    /// (a tab never drawn has no panel to keep); the tab shown is left to the first-useful-tab rule.
    pub(super) fn keep_side(&mut self) {
        if !self.side_hidden && self.layout.side.w > 0.0 {
            self.side_choice = Some(true);
        }
    }

    /// As `react`, and when the terminal opens for a question Chat cannot answer (Claude Code may
    /// be waiting, a permission prompt Chat cannot read whole), it takes the keyboard so the answer
    /// can be typed at once; not while someone types in the message box, whose next keys would
    /// land on that prompt.
    fn react_at(&mut self, reason: Option<Reason>, now: Instant) -> bool {
        let closed = self.drawer == Drawer::Closed;
        let changed = self.react(reason);
        if closed && matches!(self.drawer, Drawer::Auto(Reason::Tool | Reason::Permission)) && !self.keeps_keyboard(now)
        {
            self.drawer_focus = true;
        }
        changed
    }

    /// The keyboard stays with Chat rather than going to the terminal by itself: a key went to the
    /// message box or to a shell shown in the drawer a moment ago, the box or a card's field
    /// holds text, or the conversation has a selection. The next key (Enter, a digit, Ctrl+C)
    /// would otherwise land on Claude Code's prompt.
    pub(super) fn keeps_keyboard(&self, now: Instant) -> bool {
        self.typed_at.is_some_and(|at| now.saturating_duration_since(at) < TYPING)
            || self.shell_typed_at.is_some_and(|at| now.saturating_duration_since(at) < TYPING)
            || self.shell_keys_held.is_some()
            || !self.editor.text.trim().is_empty()
            || !self.chips.is_empty()
            || self.question.has_text()
            || self.selection
    }

    /// Whether the conversation has a selection, from the pane, each tick.
    pub(super) fn set_selection(&mut self, selection: bool) {
        self.selection = selection;
    }

    fn react(&mut self, reason: Option<Reason>) -> bool {
        let before = (self.drawer, self.reason);
        self.reason = reason;
        // Whatever Claude Code asks for, the drawer shows Claude's terminal, not a shell.
        let back = self.claude_wants_drawer() && self.drawer_back_to_claude();
        // A question or request the card can answer does not open the drawer, and closes one it opened.
        // A command's results and menus now show in the conversation: a slash command alone does
        // not open it either. Nor does an unreadable question, unclear wait or bell: the
        // terminal card shows those in the conversation and opens the drawer on a click.
        let reason = reason.filter(|r| {
            !matches!(
                r,
                Reason::Question
                    | Reason::QuestionTerminal
                    | Reason::Approval
                    | Reason::Menu
                    | Reason::Slash
                    | Reason::Tool
                    | Reason::Bell
            )
        });
        match (self.drawer, reason) {
            (Drawer::Closed, Some(reason)) if Some(reason) != self.suppressed => self.drawer = Drawer::Auto(reason),
            (Drawer::Auto(_), Some(reason)) => self.drawer = Drawer::Auto(reason),
            (
                Drawer::Auto(Reason::Tool | Reason::Bell | Reason::Slash | Reason::Permission | Reason::Identity),
                None,
            ) => {
                self.drawer = Drawer::Closed;
                self.drawer_focus = false;
                self.resizing = None;
            }
            _ => {}
        }
        back || before != (self.drawer, self.reason)
    }

    pub(crate) fn turn_running(&self) -> bool {
        self.last_gate == Some(Gate::Running) && !self.resting_at_gate
    }

    /// The transcript's pending call runs: the screen shows the CLI's working line, and the call
    /// has been pending for a moment (a permission prompt is drawn as soon as it is written).
    pub(super) fn call_running(&self, term: &crate::term::Term, now: Instant) -> bool {
        !self.demo
            && submission::screen::working(&term.screen)
            && self.pending.is_some_and(|(_, at)| now.saturating_duration_since(at) >= QUIET)
    }

    fn can_stop(&self, info: &ChatInfo) -> bool {
        self.reason.is_none() && self.fresh_turn_to_stop(info)
    }

    fn fresh_turn_to_stop(&self, info: &ChatInfo) -> bool {
        self.fresh
            && !self.identity_unverified
            && info.pending.is_none()
            && info.latest.is_some_and(|(_, phase)| phase == ChatPhase::Active)
            && info.prompt.is_some_and(|prompt| self.stopped != Some((info.generation, prompt)))
    }

    /// The session has no message yet and none on its way: Chat greets, with the message box in
    /// the middle of the window.
    pub(super) fn welcome(&self, model: &crate::view::model::Model) -> bool {
        self.enabled
            && model.agent.is_none()
            && model.items.is_empty()
            && !model.has_earlier
            && model.error.is_none()
            && model.missing_notice.is_none()
            && (self.awaiting_transcript || model.loaded)
            && !self.first_sent
            && self.queue.is_none()
            && self.outbox.is_empty()
            && self.waiting().is_none()
            && !self.question.asks(model)
    }

    /// A demo pane: no program behind it; its writes are simulated.
    pub(crate) fn is_demo(&self) -> bool {
        self.demo
    }

    pub(super) fn stop_ready(&self, info: &ChatInfo, term: &crate::term::Term, title: &str, now: Instant) -> bool {
        self.fresh_turn_to_stop(info)
            && !term.screen.modes().alt_screen
            && self.decision(info, term, title, now) == (Gate::Running, None)
    }

    fn toggle_drawer(&mut self) {
        terminal_card::keep(self);
        if self.drawer == Drawer::Closed {
            self.open_drawer();
        } else {
            self.suppressed = self.reason;
            self.drawer = Drawer::Closed;
            self.drawer_focus = false;
            self.resizing = None;
        }
    }

    /// Opens the terminal drawer, if it is closed, and gives it the keyboard.
    pub(crate) fn show_terminal(&mut self) {
        if self.drawer == Drawer::Closed {
            self.open_drawer();
        } else {
            self.drawer_focus = true;
        }
    }

    /// Opens the drawer on Claude's terminal (never on a shell: whatever opens it is about Claude
    /// Code) and gives it the keyboard.
    pub(super) fn open_drawer(&mut self) {
        terminal_card::keep(self);
        self.drawer_back_to_claude();
        self.drawer = Drawer::Manual;
        self.drawer_focus = true;
        self.drawer_key_held = true;
    }

    /// Whether a key for the terminal is only the repeat of the one that opened the drawer (Enter
    /// held down on "Open terminal"): it would answer what the terminal highlights.
    pub(crate) fn drops_held_key(&mut self, repeat: bool) -> bool {
        self.drawer_key_held &= repeat;
        self.drawer_key_held
    }

    /// The same for the text such a key types beside its press: Space opens the drawer too.
    pub(crate) fn drops_held_text(&self, text: &str) -> bool {
        self.drawer_key_held && text == " "
    }

    pub(super) fn shell_manager_focus(&mut self) -> bool {
        if self.enabled {
            self.open_drawer();
            self.commands.open = false;
        }
        !self.locked() && self.reason.is_none() && self.recovery_notice().is_none()
    }

    pub(super) fn detail_side(&self) -> Option<Side> {
        (self.enabled && !self.side_hidden && self.layout.side.w > 0.0).then_some(self.side)
    }

    pub(super) fn agent_timer_area(&self, session_side: Option<Side>, session_area: Rect) -> Option<Rect> {
        if !self.details.visible_agent_timer {
            return None;
        }
        if self.enabled {
            (self.detail_side() == Some(Side::Agents)).then_some(self.layout.side)
        } else {
            (session_side == Some(Side::Agents)).then_some(session_area)
        }
    }
}

#[cfg(test)]
mod tests;

/// What a sleeping tab's notice says about its wake that keeps failing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeNote {
    /// Tried again and again for a minute and more: "Try again" and "Close tab" (review V3-N2:
    /// no "Start fresh", which only did what "Try again" does).
    Stuck,
}

impl WakeNote {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Stuck => "Claude Code could not be started again in this tab (the session may be open elsewhere).",
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: how many times the gate's decision was made on this thread.
    pub(crate) static DECISIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: check a kept tick decision against a fresh one (off only for timings).
    pub(crate) static CHECK_KEPT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}
