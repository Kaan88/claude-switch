//! Chat in a stream tab (`stream_tab`, docs/JSON-MODE.md): sends, Stop, slash commands, the
//! gate and the notices, from the stream's [`Session`] instead of the terminal's screen. Stream
//! tabs branch off here, before any terminal code; the terminal-driven path is not touched.

use super::commands::JsonCommand;
use super::{Gate, Reason};
use crate::attention::Happened;
use crate::cc_update::CcUpdate;
use crate::tabs::{CliRename, Tab};
use claude_switch_core::marks::{HandoverRename, Marks};
use claude_switch_stream::session::{AUTO_MODE, ConfirmedRename, Event, Hold, PERMISSION_MODE, SETTINGS, Session};
use claude_switch_stream::wire::{Content, Part, Request};
use std::time::Instant;

pub(super) const UNRECORDED: &str = "JSON mode requires a checked Claude Code version.";
pub(crate) const IDENTITY: &str = "Claude Code named another session: Chat stopped sending to this tab.";
const NO_REPLY: &str = "Claude Code did not answer a request from Chat.";
const AUTO_REFUSED: &str = "Claude Code refused Auto mode. The mode chip will skip Auto for this session.";
/// Auto refused for another reason than the settings (the model): the chip still offers it.
const AUTO_REFUSED_NOW: &str = "Claude Code refused Auto mode.";
const MODE_REFUSED: &str = "Claude Code refused the permission mode change.";
const NO_STOP_REPLY: &str = "Claude Code did not answer Stop in time; press Stop again if the turn still runs.";
/// `initialize` got no answer: what was typed meanwhile is back in the box, and nothing goes
/// unless the user sends it again (a late answer still starts the tab).
const NOT_STARTED_IN_TIME: &str = "Claude Code has not answered since it was started, so nothing was sent; your message is back in the box. Wait, or close the tab and open the session again.";
const UNCONFIRMED: &str = "Claude Code did not confirm a message.";
/// After the `initialize` timeout a Send is not held with no word: it stays in the box.
const NOT_ANSWERED: &str = "Claude Code has not answered since it was started, so nothing was sent; your message stays in the box. Wait, or close the tab and open the session again.";
const UNREADABLE: &str = "Claude Code wrote something Chat could not read. If it seems to wait, Stop, or close the tab and open the session again.";
const CANNOT_ANSWER: &str =
    "Claude Code asked something Chat cannot answer; it was declined. Stop, or use the terminal.";
const ELICITATION: &str =
    "An MCP server asked a question; Chat declined it (questions from MCP servers need the terminal).";
const PICTURE_UNREADABLE: &str = "A picture could not be read as an image. Remove it to send.";
const PICTURE_TOO_LARGE: &str =
    "A picture is larger than JSON mode sends (3.75 MiB as PNG). Remove it, or paste a smaller one.";
/// The largest picture JSON mode sends, as PNG bytes: its base64 stays within the API's 5 MB per
/// image. Claude Code's own limits on an image block are not recorded (Stage 0 sent 32×32).
const PICTURE_MAX: usize = 3 * 1024 * 1024 + 768 * 1024;
const TERMINAL_ONLY: &str = "This command only works in the terminal, so it was not sent. Switch this tab to the terminal (the CLI button), then run it there.";
/// `/rewind` typed: JSON mode rewinds from the message itself (`question::rewind::stream`).
const REWIND_FROM_MESSAGE: &str =
    "In JSON mode, rewind from the message itself: Rewind under it, or \"Rewind to here…\" in its right-click menu.";
/// `/resume` typed: Switch opens the Sessions list instead (`AppState::json_instead`).
pub(super) const RESUME_FROM_LIST: &str =
    "In JSON mode, open another session from the Sessions list; /resume is not available here.";
/// `/mcp` typed in a JSON tab: Switch's own MCP servers page opens instead (owner, 2026-12-06).
pub(super) const MCP_IN_SETTINGS: &str = "In JSON mode, Claude Code's MCP servers are in Settings, opened for you.";
/// `/config` (or `/settings`) typed in a JSON tab: the Claude Code settings pages open instead.
pub(super) const CONFIG_IN_SETTINGS: &str =
    "In JSON mode, Claude Code's settings are in Switch's Settings, opened for you.";
/// `/model` or `/effort` alone in a JSON tab: its chip's menu opens instead.
pub(super) const MODEL_FROM_CHIP: &str = "Choose the model from the model chip under the box.";
pub(super) const EFFORT_FROM_CHIP: &str = "Choose the effort from the effort chip under the box.";
/// `/theme` typed: Switch opens its own theme setting instead (`AppState::json_instead`).
pub(super) const THEME_IN_SETTINGS: &str =
    "Chat follows Switch's own theme: Settings › Appearance › Theme. /theme is not available in JSON mode.";
const VIM_NONE: &str = "Chat's box has no Vim mode; /vim is not available in JSON mode.";
/// `/plan open` and `/plan share` show the plan file in the terminal's editor or share it.
const PLAN_OPEN: &str = "Opening or sharing the plan needs the terminal; /plan alone turns plan mode on.";
const PLAN_ALREADY: &str = "Already in plan mode.";
const PLAN_ATTACHMENTS: &str = "/plan takes no attachments in JSON mode: send /plan, then your message with them.";
const PLAN_WAITING: &str = "Plan mode is being turned on; send again once Claude Code answers.";
const ENDED: &str = "Claude Code ended.";
const STARTING: &str = "Starting Claude Code…";
const CONTROL: &str = "The message has a control character Claude Code cannot take.";

impl super::Chat {
    /// A line in the composer's notice from the stream tab's window side (`stream_tab`).
    pub(crate) fn stream_notice(&mut self, text: &'static str) {
        self.refused(text, None);
    }

    /// A new process starts: an earlier one's version refusal and its notice go.
    pub(crate) fn clear_json_refusal(&mut self) {
        if self.json_refusal.take().is_some() && self.error == Some(UNRECORDED) {
            self.error = None;
        }
    }

    /// Settings › Chat turned next-prompt suggestions off: the one shown goes.
    pub(crate) fn drop_suggestion(&mut self) {
        self.popups.next_prompt = None;
    }

    /// The next-prompt suggestion shown under the empty box.
    #[cfg(test)]
    pub(crate) fn suggestion(&self) -> Option<&str> {
        self.popups.next_prompt.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn suggest_for_test(&mut self, text: &str) {
        self.popups.next_prompt = Some(text.to_owned());
    }
}

/// A tab whose process has not started: Send or a command asks to start it (the trust question
/// again, or another try), and what was typed stays in the box. Whether it was such a tab.
fn not_started(tab: &mut Tab) -> bool {
    let Tab { stream, pane, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return false };
    let Some(waiting) = st.waiting.as_mut() else { return false };
    waiting.asked = false;
    pane.chat.refused(STARTING, None);
    true
}

/// What the composer's gate is for a stream tab.
pub(super) fn gate(session: &Session) -> (Gate, Option<Reason>) {
    match session.hold() {
        Some(Hold::Ended | Hold::Leaving) => (Gate::Ended, Some(Reason::Ended)),
        Some(Hold::Identity) => (Gate::Check, Some(Reason::Identity)),
        Some(Hold::Starting) => (Gate::Check, Some(Reason::Starting)),
        Some(Hold::Resetting) => (Gate::Check, Some(Reason::Starting)),
        Some(Hold::Asked) => (Gate::Check, Some(Reason::Approval)),
        Some(Hold::Rewinding) => (Gate::Check, Some(Reason::Rewinding)),
        None if session.turn().is_some() => (Gate::Running, None),
        None => (Gate::Ready, None),
    }
}

/// Why a message was refused, in the composer's words.
fn refusal(session: &Session, hold: Hold) -> &'static str {
    if hold == Hold::Starting && session.start_overdue() { NOT_ANSWERED } else { hold_text(hold) }
}

fn hold_text(hold: Hold) -> &'static str {
    match hold {
        Hold::Starting | Hold::Resetting => STARTING,
        Hold::Leaving | Hold::Ended => ENDED,
        Hold::Identity => IDENTITY,
        Hold::Asked => Reason::Approval.label(),
        Hold::Rewinding => Reason::Rewinding.label(),
    }
}

fn new_uuid() -> String {
    crate::compact_open::session_id().unwrap_or_else(|_| {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let hex = format!("{n:032x}");
        format!("{}-{}-4{}-8{}-{}", &hex[0..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..32])
    })
}

#[derive(Default)]
#[must_use]
pub(crate) struct Drained {
    pub redraw: bool,
    rename: Option<ConfirmedRename>,
}

impl Drained {
    pub fn record_rename(&self, marks: &mut Marks) -> bool {
        self.rename.as_ref().is_some_and(|r| {
            marks.confirm_handover_rename(
                &r.session,
                HandoverRename::Stream { name: &r.name, request_id: &r.request_id },
            )
        })
    }
}

/// What a stream tab's process wrote since the last call, and what it means for Chat.
/// `keep`: the start-up update is off in the settings as they are now (JSON mode is not refused).
pub(crate) fn drain(
    tab: &mut Tab,
    now: Instant,
    shown: bool,
    attended: bool,
    updates: &CcUpdate,
    keep: bool,
) -> Drained {
    let Tab { stream, pane, attention, term, session, resume_id, program_title, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return Drained::default() };
    pane.chat.commands.json_tab();
    if st.waiting.is_some() {
        return Drained::default();
    }
    let mut changed = false;
    let mut strip = false;
    let mut rename = None;
    st.flush();
    let mut events = Vec::new();
    // Read before the drain: the reader marks the end of stdout only after its last line, so a
    // drain after that saw every line the process wrote before it was gone.
    let closed = st.link.closed();
    for (line, bytes) in st.link.drain_sized() {
        st.log.incoming(&line, bytes);
        events.extend(st.session.feed(line, now));
        changed = true;
    }
    // Keep-alives never reach the window, but they are signs of life for the confirmation wait.
    if let Some(at) = st.link.heard() {
        st.session.heard(at);
    }
    events.extend(st.session.tick(now));
    st.poll_leave(now);
    if !st.ended && st.gone(closed, now) {
        st.ended = true;
        let code = st.link.exit_code();
        events.extend(st.session.ended(code));
        term.finish(mdshared_pty::Exit { code: code.map(|c| c as u32), signal: None });
    }
    for event in events {
        changed = true;
        match event {
            Event::Ready { version } => {
                pane.chat.json_refusal = updates.json_refusal(version.as_deref(), keep);
                if pane.chat.json_refusal.is_some() {
                    // Nothing typed while starting goes to an unrecorded version: back in the box.
                    let held = st.session.take_held();
                    if !held.is_empty() {
                        put_back(&mut pane.chat, held.join("\n\n"));
                    }
                    pane.chat.refused(UNRECORDED, None);
                    st.leave(now);
                } else {
                    super::mcp_warning::on_model(pane, st, &mut tab.mcp_warned);
                    // The version is taken: a launch's first message (a handover's) goes now, then
                    // what the user said while starting.
                    let first = st.first.take().map(|first| (new_uuid(), Content::Text(first)));
                    st.session.accept_with(now, first);
                    // Claude Code's own Ultracode, for the effort menu and chip (asked again after
                    // each turn: `/effort ultracode` ends as one).
                    st.session.request(Request::GetSettings, now);
                }
            }
            Event::Asked { request_id } => {
                if !handover_read(st, &pane.chat, resume_id.as_deref(), &request_id) {
                    let question = st.session.ask(&request_id).is_some_and(|ask| ask.tool == "AskUserQuestion");
                    let what = if question { Happened::Question } else { Happened::Permission };
                    attention.signal(attended, Some(what));
                }
            }
            Event::TurnEnded { error, reason } => {
                pane.chat.layout_notice = None;
                // The handover's first turn is over: Reads of its file are not answered any more.
                pane.chat.drop_handover_read("the first turn ended");
                let what = match reason {
                    Some(reason) if reason.starts_with("aborted") => Happened::Stopped,
                    _ if error => Happened::Failed,
                    _ => Happened::Finished,
                };
                attention.signal(attended, Some(what));
                pane.turn_ended();
                st.session.request(Request::GetSettings, now);
            }
            Event::Read | Event::Tasks | Event::Compacting(_) => pane.model.poll(),
            Event::ToolCall { name, .. } => super::mcp_warning::on_call(pane, st, &mut tab.mcp_warned, &name),
            Event::McpStarted => {
                st.mcp_support_pending = true;
                pane.chat.mcp_warning.take_if(|t| super::mcp_warning::is_task_notice(t));
            }
            Event::Connectors { state, .. } => {
                super::mcp_warning::on_connectors(pane, &mut tab.connectors_warned, state);
            }
            Event::Reset { old, new } => {
                if pane.chat.mcp_warning == Some(super::mcp_warning::SESSION) {
                    pane.chat.mcp_warning = None;
                }
                strip |= !program_title.is_empty();
                program_title.clear();
                // The new transcript's `derived-from` must name the old session (`stream_tab`).
                if let Some(old) = old {
                    st.derived =
                        Some(crate::stream_tab::Derived { old, new: new.clone(), since: now, lines_since: None });
                }
                if pane.follow_reset(&new) {
                    // Same child, fresh transcript. A job can report before identity verification
                    // finds the file, so its first records belong to this attachment too.
                    if let Some(source) = tab.auto.attach(&new, || 0, None, true) {
                        pane.inherit_monitors(source);
                    }
                    *session = Some(new.clone());
                    *resume_id = Some(new);
                } else {
                    pane.chat.refused(IDENTITY, None);
                }
            }
            Event::IdentityLost { .. } => pane.chat.refused(IDENTITY, None),
            Event::Unreadable { .. } => {
                pane.chat.refused(UNREADABLE, None);
                attention.signal(attended, None);
            }
            Event::Refused { subtype, .. } => {
                pane.chat.refused(if subtype == "elicitation" { ELICITATION } else { CANNOT_ANSWER }, None);
                attention.signal(attended, None);
            }
            Event::NoReply { what } if super::question::rewind::is_stream_rewind(what) => {
                super::question::rewind::stream_no_reply(&mut pane.chat, what);
            }
            Event::NoReply { what: "initialize" } => {
                let held = st.session.take_held();
                if !held.is_empty() {
                    put_back(&mut pane.chat, held.join("\n\n"));
                }
                pane.chat.refused(NOT_STARTED_IN_TIME, None);
            }
            Event::NoReply { what: PERMISSION_MODE } if st.plan_then.is_some() => {
                // `/plan <text>`'s mode got no answer: its line goes back, nothing is sent.
                if let Some((_, line, _)) = st.plan_then.take() {
                    put_back(&mut pane.chat, line);
                }
                pane.chat.refused(NO_REPLY, None);
            }
            Event::NoReply { what: "stop" } => pane.chat.refused(NO_STOP_REPLY, None),
            // Asked by Switch alone: no answer leaves the Ultracode entry as it was.
            Event::NoReply { what: SETTINGS } | Event::Replied { what: SETTINGS, .. } => {}
            Event::NoReply { what } => {
                super::question::stream_card::background_failed(&mut pane.chat, what);
                pane.chat.refused(NO_REPLY, None)
            }
            Event::Rewound { request_id, what, result } => {
                super::question::rewind::stream_reply(st, pane, now, &request_id, what, result);
                pane.model.poll();
            }
            Event::Replied { request_id, what: PERMISSION_MODE, ok }
                if st.plan_then.as_ref().is_some_and(|(id, ..)| *id == request_id) =>
            {
                let Some((_, line, text)) = st.plan_then.take() else { continue };
                if ok {
                    plan_text(st, pane, text, now);
                } else {
                    put_back(&mut pane.chat, line);
                    pane.chat.refused(MODE_REFUSED, None);
                }
            }
            Event::Replied { what: AUTO_MODE, ok: false, .. } => {
                pane.chat.refused(if st.session.auto_mode_refused { AUTO_REFUSED } else { AUTO_REFUSED_NOW }, None)
            }
            Event::Replied { what: PERMISSION_MODE, ok: false, .. } => pane.chat.refused(MODE_REFUSED, None),
            Event::Replied { what, ok: false, .. } => {
                super::question::stream_card::background_failed(&mut pane.chat, what);
            }
            Event::Unconfirmed { .. } => pane.chat.refused(UNCONFIRMED, None),
            Event::MessageCancelled { uuid } => pane.chat.cancel_json_pastes(std::slice::from_ref(&uuid)),
            // Stop cancelled queued messages: their text goes back into the box (owner, Q9).
            Event::PutBack { texts, uuids } => {
                pane.chat.cancel_json_pastes(&uuids);
                // Given back: never recorded, so no goal pairs a prompt with them.
                pane.chat.drop_entered_texts(&texts);
                if !texts.is_empty() {
                    put_back(&mut pane.chat, texts.join("\n\n"));
                }
            }
            Event::Ended { .. } => {
                if let Some((_, line, _)) = st.plan_then.take() {
                    put_back(&mut pane.chat, line);
                }
                if pane.chat.json_refusal.is_none() {
                    pane.chat.refused(ENDED, None);
                }
            }
            // Shown under the empty box (the terminal path's next-prompt chip); Tab or a click
            // puts it into the box, and nothing sends it but the user.
            Event::Suggestion(text) if st.suggestions => pane.chat.popups.next_prompt = Some(text),
            Event::Title(title) => {
                strip |= *program_title != title;
                *program_title = title;
            }
            Event::HandoverRenamed(r) => {
                if session.as_deref() == Some(&r.session) && pane.pinned_id() == Some(&r.session) {
                    rename = Some(r);
                }
            }
            Event::Suggestion(_) | Event::AskGone { .. } | Event::TurnByItself | Event::Replied { .. } => {}
        }
    }
    if st.mcp_support_pending && pane.model.mcp_knowledge.record_support(st) {
        st.mcp_support_pending = false;
        pane.chat.mcp_warning = None;
    }
    // A suggestion is about the turn before: gone once anything runs or is on its way.
    if !st.session.at_rest() && pane.chat.popups.next_prompt.take().is_some() {
        changed = true;
    }
    st.flush();
    let (gate, reason) = gate(&st.session);
    let chat = &mut pane.chat;
    changed |= std::mem::replace(&mut chat.cli_report.ultracode, st.session.ultracode) != st.session.ultracode;
    changed |= chat.observe_stream_model(st.session.model_set.as_ref());
    // The level `get_settings` says is applied: a JSON tab's `/effort <level>` is for this session
    // only (print mode answers "(this session only)"), and the chip shows what Claude Code applies.
    let level = st.session.effort.as_deref().and_then(|e| super::commands::EFFORT.iter().copied().find(|l| *l == e));
    if level.is_some() {
        changed |= std::mem::replace(&mut chat.cli_report.effort, level) != level;
    }
    let mode = mode_label(st.session.mode.as_deref());
    changed |= std::mem::replace(&mut chat.mode_shown, mode) != mode;
    if !st.session.slash_commands.is_empty() && st.offered != st.session.slash_commands {
        // The picker lists what this version runs headless (docs/JSON-MODE.md, "Slash commands").
        st.offered = st.session.slash_commands.clone();
        chat.commands.offer(&st.offered, &st.session.terminal_slash_commands);
        changed = true;
    }
    changed |= chat.stream_gate.replace((gate, reason)) != Some((gate, reason));
    chat.reason = reason;
    chat.last_gate = Some(gate);
    changed |= super::question::stream_card::sync(chat, &pane.model, &st.session);
    changed |= chat.question.expire_cooldown(now);
    changed |= sync_queued(chat, &st.session);
    Drained { redraw: strip || shown && changed, rename }
}

/// Text Claude Code gave back (cancelled messages, a rewound prompt) goes into the box before
/// what is there.
pub(super) fn put_back(chat: &mut super::Chat, mut text: String) {
    if !chat.editor.text.is_empty() {
        text.push_str("\n\n");
    }
    chat.editor.swap(0..0, &text);
    chat.editor.move_to(0, false);
}

/// The bubbles of a JSON tab's queued messages follow its session. Whether they changed.
pub(super) fn sync_queued(chat: &mut super::Chat, session: &Session) -> bool {
    let queued: Vec<super::queued::StreamQueued> = session
        .queued()
        .map(|s| super::queued::StreamQueued {
            uuid: s.uuid.clone(),
            text: s.text.clone(),
            picture: s.picture,
            // Switch's own message (a goal's reminder) shows, but offers no Cancel or Send now.
            asked: s.asked || s.own,
        })
        .collect();
    let send_now = session.can_send_now();
    let changed = chat.stream_queued != queued || chat.stream_send_now != send_now;
    chat.stream_queued = queued;
    chat.stream_send_now = send_now;
    changed
}

/// Send now or Cancel on the queued message the last frame drew as `n`. Nothing when it is not
/// waiting any more (its turn took it, or it was asked already). A cancelled message's text comes
/// back into the box once Claude Code confirms (`Event::PutBack`); Send now hands in that message
/// only (Stage 0: Claude Code ends the running step and runs it next).
pub(super) fn queued_action(tab: &mut Tab, now: Instant, n: usize, send_now: bool) {
    let Tab { stream, pane, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return };
    let Some(uuid) = pane.chat.queued_painted.get(n).cloned() else { return };
    let asked = if send_now { st.session.send_now(&uuid, now) } else { st.session.cancel_message(&uuid, now) };
    if asked {
        st.flush();
    }
    sync_queued(&mut pane.chat, &st.session);
}

/// An in-place handover's first message asks to read its saved file: a request of the main
/// conversation for exactly that file in the handover's new session is allowed by its id, until
/// that turn ends (the authorization a new tab gets as `--allowedTools=Read(<file>)`; a long file
/// takes several). Any other request is shown. Whether it was such a one.
fn handover_read(
    st: &crate::stream_tab::StreamTab,
    chat: &super::Chat,
    session: Option<&str>,
    request_id: &str,
) -> bool {
    let Some(read) = chat.handover_read.as_ref() else { return false };
    let Some(ask) = st.session.ask(request_id) else { return false };
    let path = ask.input_value().get("file_path").and_then(|p| p.as_str()).map(str::to_owned);
    ask.tool == "Read"
        && !ask.needs_user
        && ask.agent_id.is_none()
        && ask.unreadable.is_none()
        && path.is_some_and(|p| read.stream_matches(session, &p))
}

// The stream can wake outside the window tick. Drain only records requests.
// The tick decides whether the window permits the answer, then checks the
// still-pending request by id again.
pub(super) fn allow_handover_reads(
    st: &mut crate::stream_tab::StreamTab,
    chat: &super::Chat,
    session: Option<&str>,
) -> bool {
    let ours: Vec<_> = st
        .session
        .asks()
        .filter(|ask| handover_read(st, chat, session, &ask.request_id))
        .map(|ask| ask.request_id.clone())
        .collect();
    if ours.is_empty() {
        return false;
    }
    for request_id in ours {
        st.session.allow(&request_id, &[]);
    }
    st.flush();
    true
}

type TextParts = (String, Vec<std::ops::Range<usize>>);

struct StreamMessage {
    content: Content,
    text: String,
    ranges: Vec<std::ops::Range<usize>>,
}

/// The composer's message, as the terminal path would send it: attached paths, then the text
/// with each long paste where its mark stands, and the pasted pictures as image blocks after it
/// (Stage 0: an image block with text in one message was answered). Nothing is added for
/// Ultracode: it is Claude Code's own session switch (`/effort ultracode`), as in a terminal tab.
/// With the message's text and where each long paste stands in it.
fn message(chat: &super::Chat) -> Result<Option<StreamMessage>, &'static str> {
    let mut images = Vec::new();
    for chip in &chat.chips {
        match chip {
            super::Chip::Path(_) => {}
            super::Chip::Clipboard(picture) => {
                let png = picture.to_png().ok_or(PICTURE_UNREADABLE)?;
                if png.len() > PICTURE_MAX {
                    return Err(PICTURE_TOO_LARGE);
                }
                images.push(Part::Image {
                    media_type: "image/png".into(),
                    data: claude_switch_stream::wire::base64(&png),
                });
            }
            // Still being read from the clipboard, or failed: not sent as anything.
            super::Chip::Loading(_) | super::Chip::PictureFailed => return Err(PICTURE_UNREADABLE),
        }
    }
    let text = text_of(chat)?;
    if images.is_empty() {
        return Ok(text.map(|(text, ranges)| StreamMessage { content: Content::Text(text.clone()), text, ranges }));
    }
    let (text, ranges) = text.unwrap_or_default();
    let mut parts: Vec<Part> = (!text.is_empty()).then(|| Part::Text(text.clone())).into_iter().collect();
    parts.extend(images);
    Ok(Some(StreamMessage { content: Content::Parts(parts), text, ranges }))
}

/// The message's text with its long pastes: attached paths, then the draft as it holds it, each
/// long paste where its mark stands and exactly as it was pasted (named in `inline_pastes`, so
/// that Claude Code records it in its tags there, as in a terminal), and where each stands.
fn text_of(chat: &super::Chat) -> Result<Option<TextParts>, &'static str> {
    let mut text = String::new();
    let mut pastes = Vec::new();
    for part in chat.parts() {
        match part {
            super::pasted::Part::Typed(typed) => {
                if typed.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
                    return Err(CONTROL);
                }
                text.push_str(typed);
            }
            super::pasted::Part::Paste(paste) => {
                if paste.text.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
                    return Err(CONTROL);
                }
                let start = text.len();
                text.push_str(&paste.text);
                pastes.push(start..text.len());
            }
        }
    }
    let paths: Vec<_> = chat
        .chips
        .iter()
        .filter_map(|chip| match chip {
            super::Chip::Path(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    let paths = super::super::attach::paths(&paths);
    if !paths.is_empty() {
        if text.is_empty() {
            text = paths;
        } else {
            let at = paths.len() + 1;
            text = format!("{paths} {text}");
            pastes.iter_mut().for_each(|range| *range = range.start + at..range.end + at);
        }
    }
    Ok((!text.trim().is_empty() || !pastes.is_empty()).then_some((text, pastes)))
}

/// Send from the composer: one message, written at once, also while a turn runs (Claude Code
/// queues it). Refused only while starting is not over, after an identity loss, at the end, or
/// while the main conversation asks something.
pub(super) fn send(tab: &mut Tab, now: Instant) {
    if not_started(tab) {
        return;
    }
    let Tab { stream, pane, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return };
    let chat = &mut pane.chat;
    let StreamMessage { content, text, ranges } = match message(chat) {
        Ok(Some(message)) => message,
        Ok(None) => return,
        Err(error) => return chat.refused(error, None),
    };
    let pastes: Vec<String> = ranges.iter().map(|range| text[range.clone()].to_owned()).collect();
    // Where each long paste stands, for the transcript's record of the message.
    let generation = pane.model.chat.generation;
    let recorded = (!ranges.is_empty()).then(|| (text.clone(), ranges, generation, super::goal::transcript_end(pane)));
    let session = pane.pinned_id().map(str::to_owned);
    let entered =
        (!st.session.at_rest()).then(|| (text, pane.model.chat.generation, super::goal::transcript_end(pane)));
    let chat = &mut pane.chat;
    let uuid = new_uuid();
    match st.session.say_pasted(uuid.clone(), content, pastes, now) {
        Ok(()) => {
            if let Some((text, generation, at)) = entered {
                chat.note_entered(&text, session.as_deref(), generation, at);
            }
            if let Some((text, ranges, generation, floor)) = recorded {
                chat.note_pastes(
                    text,
                    ranges,
                    session.as_deref(),
                    generation,
                    floor,
                    super::pasted::PasteSource::Json(uuid),
                );
            }
            chat.submitted();
            st.flush();
            sync_queued(chat, &st.session);
        }
        Err(hold) => chat.refused(refusal(&st.session, hold), None),
    }
}

/// The permission mode chip: the next mode of Claude Code's own Shift+Tab cycle, by request
/// (`set_permission_mode`, seen); the chip shows what the stream then says.
pub(super) fn cycle_mode(tab: &mut Tab, now: Instant) {
    let Tab { stream, pane, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return };
    if let Some(hold) = st.session.hold() {
        return pane.chat.refused(hold_text(hold), None);
    }
    // An earlier refusal's notice is about that change, not this one.
    if pane.chat.error.is_some_and(|e| [MODE_REFUSED, AUTO_REFUSED, AUTO_REFUSED_NOW].contains(&e)) {
        pane.chat.error = None;
    }
    let next = match st.session.mode.as_deref() {
        Some("acceptEdits") => "plan",
        Some("plan") if !st.session.skips_auto() => "auto",
        Some("plan" | "auto" | "bypassPermissions" | "dontAsk") => "default",
        _ => "acceptEdits",
    };
    st.session.request(Request::SetPermissionMode { mode: next.into() }, now);
    st.flush();
}

/// The chip's words for a mode, as the terminal path shows them.
pub(super) fn mode_label(mode: Option<&str>) -> Option<&'static str> {
    Some(match mode? {
        "default" => "Default",
        "acceptEdits" => "Accept edits",
        "plan" => "Plan",
        "auto" => "Auto",
        "dontAsk" => "Don't ask",
        "bypassPermissions" => "Bypass",
        _ => return None,
    })
}

/// The tab's rename (Rename tab, a handover's name): `rename_session` by request; the stream's
/// own title change follows. `false` while the session cannot take it yet.
pub(crate) fn rename(tab: &mut Tab, now: Instant, rename: &CliRename) -> bool {
    let Some(st) = tab.stream.as_mut() else { return false };
    if st.waiting.is_some()
        || st.session.session() != Some(&rename.session)
        || st.session.hold().is_some_and(|h| h != Hold::Asked)
    {
        return false;
    }
    if rename.after_handover {
        st.session.rename_for_handover(&rename.session, &rename.name, now);
    } else {
        st.session.request(Request::RenameSession { title: rename.name.clone() }, now);
    }
    st.flush();
    true
}

/// A message of Switch's own (a goal's reminder), written as it is. Whether it went.
pub(crate) fn say_text(tab: &mut Tab, now: Instant, text: String) -> bool {
    let Some(st) = tab.stream.as_mut() else { return false };
    if st.waiting.is_some() || st.session.say_own(new_uuid(), Content::Text(text), now).is_err() {
        return false;
    }
    st.flush();
    true
}

/// Stop: ends only the turn, names it, spares background work, and puts queued messages back.
/// Whether a stop went (a turn or a sent message was there to stop).
pub(super) fn stop(tab: &mut Tab, now: Instant) -> bool {
    if let Some(st) = tab.stream.as_mut()
        && st.session.stop(now).is_some()
    {
        st.flush();
        return true;
    }
    false
}

/// A slash command, sent as message text (Claude Code runs it). One Claude Code refuses in JSON
/// mode is not sent: `/plan` asks for plan mode as the mode chip does, the others are refused with
/// what to use instead, and the line stays in the box (docs/JSON-MODE.md, "Slash commands"). One
/// not typed in the box (a chip's Clear or Compact, the effort menu's `/effort <level>`, a menu's
/// command) is Switch's own: a Stop or the process's end never puts it into the box, where it went
/// before the draft and made the two one slash line (review 2, 2026-12-03).
pub(super) fn slash(tab: &mut Tab, now: Instant, line: &str, from_editor: bool) {
    if not_started(tab) {
        return;
    }
    let Tab { stream, pane, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return };
    let chat = &mut pane.chat;
    if from_editor && chat.pasted() {
        return chat.refused(super::submission::PASTE_IN_COMMAND, None);
    }
    let name = line.trim_start_matches('/').split_whitespace().next().unwrap_or("");
    let offered = (!st.session.slash_commands.is_empty()).then_some(st.session.slash_commands.as_slice());
    match super::commands::json_command(name, offered) {
        Some(JsonCommand::Plan) => return plan(st, pane, now, line, from_editor),
        Some(JsonCommand::Refused(command)) => return chat.refused(refused_text(command), None),
        None => {}
    }
    if st.session.terminal_slash_commands.iter().any(|c| c == name) {
        return chat.refused(TERMINAL_ONLY, None);
    }
    let content = Content::Text(line.to_owned());
    let said = if from_editor {
        st.session.say(new_uuid(), content, now)
    } else {
        st.session.say_own(new_uuid(), content, now)
    };
    match said {
        Ok(()) => {
            if from_editor {
                chat.submitted();
            }
            st.flush();
        }
        Err(hold) => chat.refused(refusal(&st.session, hold), None),
    }
}

/// What the composer says for a command Claude Code refuses in JSON mode.
fn refused_text(command: &str) -> &'static str {
    match command {
        "rewind" => REWIND_FROM_MESSAGE,
        "resume" => RESUME_FROM_LIST,
        "theme" => THEME_IN_SETTINGS,
        "vim" => VIM_NONE,
        _ => TERMINAL_ONLY,
    }
}

/// The Switch window's own stand-in for a typed command in a JSON tab: the Sessions list for
/// `/resume`, the theme setting for `/theme`. Nothing is sent and nothing else changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Instead {
    Sessions,
    Appearance,
    /// Settings, Claude Code's MCP servers.
    Mcp,
    /// Settings, the Claude Code pages.
    Config,
    /// The model chip's menu.
    Model,
    /// The effort chip's menu.
    Effort,
}

impl Instead {
    /// What the box says, the line kept in it.
    pub(super) fn notice(self) -> &'static str {
        match self {
            Instead::Sessions => RESUME_FROM_LIST,
            Instead::Appearance => THEME_IN_SETTINGS,
            Instead::Mcp => MCP_IN_SETTINGS,
            Instead::Config => CONFIG_IN_SETTINGS,
            Instead::Model => MODEL_FROM_CHIP,
            Instead::Effort => EFFORT_FROM_CHIP,
        }
    }
}

/// Whether `line` in this tab is a command Switch answers with one of its own views.
pub(super) fn instead(tab: &Tab, line: &str) -> Option<Instead> {
    let st = tab.stream.as_ref()?;
    let name = line.trim().strip_prefix('/')?.split_whitespace().next()?;
    // Terminal-only panels with a screen of Switch's own (owner, 2026-12-06). With an argument
    // `/model` and `/effort` go as before; the others open their page whatever follows.
    match super::commands::bare(line).as_deref() {
        Some("model") => return Some(Instead::Model),
        Some("effort") => return Some(Instead::Effort),
        _ => {}
    }
    match name.to_ascii_lowercase().as_str() {
        "mcp" => return Some(Instead::Mcp),
        "config" | "settings" => return Some(Instead::Config),
        _ => {}
    }
    let offered = (!st.session.slash_commands.is_empty()).then_some(st.session.slash_commands.as_slice());
    match super::commands::json_command(name, offered)? {
        JsonCommand::Refused("resume") => Some(Instead::Sessions),
        JsonCommand::Refused("theme") => Some(Instead::Appearance),
        _ => None,
    }
}

/// `/plan` in a JSON tab: Claude Code answers "/plan isn't available in this environment." to the
/// text, so Switch asks for plan mode by `set_permission_mode`, with the mode chip's checks. As in
/// the terminal (2.1.335's `/plan`: `[open|<description>]`), text after it is a message asked in
/// plan mode: it goes as an ordinary message once Claude Code accepted the mode (its reply), as
/// Claude Code's own `/plan` does for a remote session; a refusal or no answer puts the line back.
fn plan(
    st: &mut crate::stream_tab::StreamTab,
    pane: &mut crate::view::Pane,
    now: Instant,
    line: &str,
    from_editor: bool,
) {
    let chat = &mut pane.chat;
    if let Some(hold) = st.session.hold() {
        return chat.refused(refusal(&st.session, hold), None);
    }
    let text = line.trim().trim_start_matches('/').split_once(char::is_whitespace).map_or("", |(_, t)| t.trim());
    if matches!(text, "open" | "share") {
        return chat.refused(PLAN_OPEN, None);
    }
    // Attachments are not dropped: Send clears them with the box.
    if !chat.chips.is_empty() || chat.pasted() {
        return chat.refused(PLAN_ATTACHMENTS, None);
    }
    if st.plan_then.is_some() {
        return chat.refused(PLAN_WAITING, None);
    }
    let text = text.to_owned();
    if st.session.mode.as_deref() == Some("plan") {
        if text.is_empty() {
            return chat.refused(PLAN_ALREADY, None);
        }
        if from_editor {
            chat.submitted();
        }
        return plan_text(st, pane, text, now);
    }
    let id = st.session.request(Request::SetPermissionMode { mode: "plan".into() }, now);
    if !text.is_empty() {
        st.plan_then = Some((id, line.trim().to_owned(), text));
    }
    if from_editor {
        chat.submitted();
    }
    st.flush();
}

/// `/plan <text>`'s text, once plan mode is on: an ordinary message of the user's, as Send writes
/// it. Refused (an identity loss, the end) it goes back into the box.
fn plan_text(st: &mut crate::stream_tab::StreamTab, pane: &mut crate::view::Pane, text: String, now: Instant) {
    let session = pane.pinned_id().map(str::to_owned);
    let entered =
        (!st.session.at_rest()).then(|| (text.clone(), pane.model.chat.generation, super::goal::transcript_end(pane)));
    let chat = &mut pane.chat;
    match st.session.say(new_uuid(), Content::Text(text.clone()), now) {
        Ok(()) => {
            if let Some((text, generation, at)) = entered {
                chat.note_entered(&text, session.as_deref(), generation, at);
            }
            st.flush();
            sync_queued(chat, &st.session);
        }
        Err(hold) => {
            put_back(chat, text);
            chat.refused(refusal(&st.session, hold), None);
        }
    }
}

#[cfg(test)]
mod tests;
