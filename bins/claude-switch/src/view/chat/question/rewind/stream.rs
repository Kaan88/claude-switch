//! Rewind in a JSON tab (owner, Q6), by Claude Code's own requests instead of its rewind list
//! (recorded with 2.1.333, `fixtures/2.1.333/rewind`):
//!
//! 1. "Rewind to here…" on a prompt, only at rest with no background work: `rewind_files` as a
//!    dry run names the files Claude Code changed since that prompt (it backs them up only with
//!    file checkpointing on, which a JSON tab's launch turns on).
//! 2. The card offers Claude Code's own choices for that: "Restore code and conversation",
//!    "Restore conversation", "Restore code" (the code ones only when files would change) and
//!    "Never mind". Nothing goes without a click.
//! 3. At the click, what the card was drawn for must still hold: the newest prompt Chat shows is
//!    the one it named as seen, no compaction came after the message, and, for a choice that
//!    restores files, a new dry run says what the shown one said; else nothing is sent and the
//!    card says why. Then the files first (`rewind_files`), then the conversation
//!    (`rewind_conversation`, naming the newest prompt Chat shows, so Claude Code refuses if it
//!    holds a later one). Claude Code has no dry run for the conversation, and nothing recorded
//!    says file backups outlive a conversation rewind, so its own order stays and what can refuse
//!    the conversation is checked before any file is touched. Claude Code writes
//!    the rewind into the transcript (a `last-prompt` record naming the kept leaf), so the
//!    conversation here drops the later turns at once, and the prompt's text comes back into the
//!    box, as the terminal's rewind puts it back into its input.
//!
//! Before each request the tab must still be at rest; any refusal stops with Claude Code's reason.
//! "Summarize from here" and "Summarize up to here" are not offered: no request for them was
//! recorded.
use super::*;
use claude_switch_core::transcript::{Item, NoticeKind};
use claude_switch_stream::session::{REWIND_CONVERSATION, REWIND_FILES, REWIND_PREVIEW};
use claude_switch_stream::wire::Request;
use serde_json::Value;
use std::io::{BufRead as _, Read as _, Seek as _};

const NOT_STARTED: &str = "Claude Code has not started in this tab, so nothing was rewound.";
const NOT_AT_REST: &str = "Claude Code is busy (a turn runs, something is asked or a message waits), so nothing was rewound. Rewind once it is done.";
const BACKGROUND: &str = "Background work still runs (a subagent, a background shell or a task), so nothing was rewound. Rewind once it has ended, or stop it first.";
const NO_ID: &str = "Chat could not read this message's id from the transcript, so nothing was rewound.";
/// A preview (a dry run) got no answer: nothing changed, and nothing waits for it.
const NO_PREVIEW: &str = "Claude Code did not answer in time, so nothing was rewound.";
/// The files or the conversation got no answer: Claude Code may still be doing it, so nothing
/// is sent until it answers or ends (`Session::rewinding`).
const NO_ANSWER: &str = "Claude Code did not answer the rewind in time. Nothing is sent until it answers; then check the conversation and the files. If it never answers, close the tab to free it.";
const PENDING: &str = "Claude Code has not answered the last rewind yet, so nothing was rewound.";
const UNSEEN: &str =
    "Claude Code holds a later message than Chat shows, so nothing was rewound. Try again once it shows here.";
const NOT_FOUND: &str = "Claude Code no longer has this message in its conversation (compacted or rewound already), so nothing was rewound.";
const REFUSED: &str = "Claude Code did not rewind the conversation.";
const FILES_REFUSED: &str = "Claude Code could not restore the files, so nothing was rewound.";
const FILES_ONLY_DONE: &str = "The files were restored, but Claude Code did not rewind the conversation.";
/// A newer prompt shows than the one the card named as seen.
const MOVED_ON: &str =
    "The conversation changed since this rewind was offered, so nothing was rewound. Open Rewind again.";
/// Claude Code rewinds its conversation only after the last compaction (`target_not_found`).
const BEHIND_COMPACTION: &str = "This message is before a compaction, and Claude Code rewinds the conversation only after the last one, so nothing was rewound.";
/// The new dry run at the click did not say what the shown one said.
const PREVIEW_CHANGED: &str =
    "What would change is not what the card showed any more, so nothing was restored: check it and choose again.";
/// Shown in the box once done.
const REWOUND: &str = "Rewound: the conversation is back to before that message, and its text is in the box.";
const REWOUND_FILES: &str =
    "Rewound: the conversation and the files are back to before that message, and its text is in the box.";
const FILES_RESTORED: &str = "The files are back to before that message; the conversation is unchanged.";
/// The files' answer came after the card said there was none: they were restored, and nothing
/// more was asked (the conversation was not rewound).
const FILES_LATE: &str =
    "Claude Code restored the files after all, later than it should have; the conversation was not rewound.";
/// The conversation's answer came after the card said there was none.
const REWOUND_LATE: &str =
    "Claude Code rewound the conversation after all, later than it should have; the message's text is in the box.";
const REWOUND_LATE_KEPT: &str = "Claude Code rewound the conversation after all, later than it should have; the box was not empty, so the message's text is one Ctrl+Z away.";
const CHECKING: &str = "Asking Claude Code what would change…";

/// Claude Code's own words for each choice (its rewind screen, 2.1.332).
const BOTH: &str = "Restore code and conversation";
const CONVERSATION: &str = "Restore conversation";
const CODE: &str = "Restore code";
const NEVER_MIND: &str = "Never mind";
const WARNING: &str =
    "⚠ Restored files go back whole, losing later changes by anyone. Bash changes to other files are not undone.";
/// The file names the card lists at most.
const FILES_SHOWN: usize = 3;

/// The rewind's requests and what the preview said.
#[derive(Clone, Debug)]
pub(in crate::view::chat) struct Json {
    /// The chosen prompt's uuid, and its item.
    target: String,
    item: ItemId,
    /// The newest prompt Chat shows: its uuid, and where it stands (its item, in the transcript
    /// read then), so that a click asks only whether that is still the newest, without reading
    /// the record again (review 2, 2026-12-03: up to 64 MiB on the window's thread each time).
    last_seen: String,
    last_seen_at: Option<(ItemId, std::path::PathBuf)>,
    /// The request on its way, and which.
    request: Option<(String, &'static str)>,
    /// The files are offered: the preview named some, and Claude Code can restore them.
    code: bool,
    /// The choice asked for the conversation after the files.
    then_conversation: bool,
    files_restored: bool,
    /// The request whose answer did not come in time: a late answer is still said.
    late: Option<(String, &'static str)>,
    /// What the shown preview said ([`preview_key`]).
    preview: Option<String>,
    /// The dry run on its way was asked at a click that restores files: the files go only if it
    /// says what the shown one said.
    chosen: bool,
}

impl Json {
    /// The card's words while a request is on its way.
    pub(super) fn waiting_words(&self) -> &'static str {
        match self.request {
            Some((_, REWIND_PREVIEW)) => CHECKING,
            _ => REWINDING,
        }
    }
}

/// One of the rewind's requests (for `Event::NoReply`).
pub(in crate::view::chat) fn is_stream_rewind(what: &str) -> bool {
    matches!(what, REWIND_PREVIEW | REWIND_FILES | REWIND_CONVERSATION)
}

/// Why the tab may not rewind now: never while a turn runs, something is asked, a message waits,
/// a handover or goal is on its way, or background work runs.
fn busy(tab: &Tab) -> Option<&'static str> {
    let Some(st) = tab.stream.as_ref() else { return Some(NOT_STARTED) };
    if st.waiting.is_some() || st.ended {
        return Some(NOT_STARTED);
    }
    if st.session.rewinding() {
        return Some(PENDING);
    }
    if !st.session.at_rest() || st.session.hold().is_some() || tab.in_place.is_some() || tab.goal_sending.is_some() {
        return Some(NOT_AT_REST);
    }
    let pane = tab.pane.as_ref()?;
    if background(pane) {
        return Some(BACKGROUND);
    }
    None
}

/// Background work runs (a subagent, a background shell, a task that has not reported).
fn background(pane: &crate::view::Pane) -> bool {
    pane.chat.question.background_running() || crate::view::chat::goal::background_hold(pane).is_some()
}

/// The newest prompt the conversation shows.
fn newest_prompt(items: &std::collections::BTreeMap<ItemId, Item>) -> Option<ItemId> {
    items.iter().rev().find(|(_, i)| matches!(i.kind, ItemKind::Prompt { .. })).map(|(id, _)| *id)
}

/// A compaction came after the prompt at `item`: Claude Code's conversation no longer holds it.
fn behind_compaction(items: &std::collections::BTreeMap<ItemId, Item>, item: ItemId) -> bool {
    items.range(item..).any(|(_, i)| matches!(i.kind, ItemKind::Notice { kind: NoticeKind::Compaction, .. }))
}

/// Why what the card was drawn for no longer holds, if it does not: a compaction after its
/// message, or a newer prompt than the one it named as seen.
fn moved_on(pane: &crate::view::Pane, json: &Json) -> Option<&'static str> {
    let items = &pane.model.items;
    if behind_compaction(items, json.item) {
        return Some(BEHIND_COMPACTION);
    }
    let now = newest_prompt(items).zip(pane.transcript_source.find_file());
    (json.last_seen_at.is_none() || now != json.last_seen_at).then_some(MOVED_ON)
}

/// What a preview says that a click acts on: whether Claude Code can restore, which files, how
/// much, or its error.
fn preview_key(result: &Result<Value, String>) -> String {
    match result {
        Ok(v) => {
            let mut files: Vec<&str> =
                v["filesChanged"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            files.sort_unstable();
            serde_json::json!([v["canRewind"], files, v["insertions"], v["deletions"], v["error"]]).to_string()
        }
        Err(e) => format!("error {e}"),
    }
}

/// The `uuid` of the transcript record at `offset` (an item's id is its line's offset). Read on
/// the window's thread at a click, so only the record's `type` and `uuid` are taken from it: a
/// prompt with pictures can be tens of megabytes, which were built into a whole JSON tree for two
/// strings, twice per click (review, 2026-12-03).
fn uuid_at(path: &std::path::Path, offset: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(std::io::SeekFrom::Start(offset)).ok()?;
    let mut line = Vec::new();
    // A prompt with pictures can be long; a record past this is not read.
    std::io::BufReader::with_capacity(1 << 16, file.take(64 << 20)).read_until(b'\n', &mut line).ok()?;
    let (kind, uuid) = claude_switch_core::transcript::record_head(&line)?;
    (kind == "user").then_some(uuid).flatten()
}

/// "Rewind to here…" on the prompt at `item` in a JSON tab: the dry run, at rest only.
pub(super) fn start(tab: &mut Tab, now: Instant, item: ItemId) {
    let pane = tab.pane.as_ref().expect("Chat pane");
    let card = &pane.chat.question;
    if card.rewind.as_ref().is_some_and(|r| !r.failed()) || card.shown.is_some() {
        return;
    }
    let items = &pane.model.items;
    let prompt = items.get(&item).and_then(crate::view::chat::recall::prompt_text).filter(|p| listed(p));
    let newest = newest_prompt(items);
    let behind = behind_compaction(items, item);
    let path = pane.transcript_source.find_file();
    // The chosen prompt is often the newest: its record is read once.
    let ids = path.as_deref().and_then(|path| {
        let target = uuid_at(path, item.offset)?;
        let newest = newest?;
        let seen = if newest.offset == item.offset { target.clone() } else { uuid_at(path, newest.offset)? };
        Some((target, seen))
    });
    let last_seen_at = newest.zip(path.clone());
    let mut rewind = Rewind {
        prompt: prompt.map(str::to_owned).unwrap_or_default(),
        later: Vec::new(),
        stage: Stage::Failed,
        actions: None,
        error: None,
        note: None,
        due: None,
        epoch: 0,
        detail: None,
        json: None,
    };
    rewind.error = match (prompt, &ids) {
        (None, _) => Some(NOT_PROMPT),
        (_, None) => Some(NO_ID),
        _ if behind => Some(BEHIND_COMPACTION),
        _ => busy(tab),
    };
    if let (None, Some((target, last_seen))) = (rewind.error, ids) {
        let st = tab.stream.as_mut().expect("a JSON tab");
        let body = Request::RewindFiles { user_message_id: target.clone(), dry_run: true };
        match st.session.rewind(body, now) {
            Some(id) => {
                st.flush();
                rewind.stage = Stage::Asked;
                rewind.json = Some(Json {
                    target,
                    item,
                    last_seen,
                    last_seen_at,
                    request: Some((id, REWIND_PREVIEW)),
                    code: false,
                    then_conversation: false,
                    files_restored: false,
                    late: None,
                    preview: None,
                    chosen: false,
                });
            }
            None => rewind.error = Some(NOT_AT_REST),
        }
    }
    if rewind.json.is_none() {
        // A refusal still keeps the card's own words, as the terminal path's does.
        rewind.json = Some(Json {
            target: String::new(),
            item,
            last_seen: String::new(),
            last_seen_at: None,
            request: None,
            code: false,
            then_conversation: false,
            files_restored: false,
            late: None,
            preview: None,
            chosen: false,
        });
    }
    tab.pane.as_mut().unwrap().chat.question.rewind = Some(rewind);
}

/// The choices once the preview came: Claude Code's own, the code ones only for files it can
/// restore.
fn offer(rewind: &mut Rewind, preview: Result<&Value, &str>) {
    let json = rewind.json.as_mut().expect("a JSON rewind");
    let files: Vec<&str> = preview
        .ok()
        .and_then(|v| v["filesChanged"].as_array())
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let can = preview.is_ok_and(|v| v["canRewind"] == true);
    json.code = can && !files.is_empty();
    let mut body = vec!["The conversation goes back to before this message.".to_owned()];
    if json.code {
        let count = |key: &str| preview.ok().and_then(|v| v[key].as_u64()).unwrap_or(0);
        let named: Vec<&str> =
            files.iter().take(FILES_SHOWN).map(|f| f.rsplit(['\\', '/']).next().unwrap_or(f)).collect();
        let more = files.len().saturating_sub(FILES_SHOWN);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        body.push(format!(
            "The code will be restored +{} -{} in {}{more}.",
            count("insertions"),
            count("deletions"),
            named.join(", ")
        ));
        body.push(WARNING.to_owned());
    } else {
        let why = match preview {
            Ok(v) if v["canRewind"] == false => v["error"].as_str().map(|e| format!(" ({e})")),
            Err(e) => Some(format!(" ({e})")),
            Ok(_) => None,
        };
        body.push(match why {
            Some(why) => format!("The code will be unchanged: Claude Code cannot restore it{why}."),
            None => "The code will be unchanged.".to_owned(),
        });
    }
    let choices: Vec<String> =
        if json.code { vec![BOTH, CONVERSATION, CODE, NEVER_MIND] } else { vec![CONVERSATION, NEVER_MIND] }
            .into_iter()
            .map(str::to_owned)
            .collect();
    rewind.actions = Some(RewindActions { quoted: rewind.prompt.clone(), body, choices, highlight: None });
    rewind.stage = Stage::Choosing;
}

fn fail_with(rewind: &mut Rewind, why: &'static str, detail: Option<String>) {
    fail(rewind, why);
    rewind.detail = detail;
    if let Some(json) = rewind.json.as_mut() {
        json.request = None;
    }
}

/// A click in the card: a choice, Never mind or Cancel (Esc), Close.
pub(super) fn press(tab: &mut Tab, now: Instant, hit: Hit) -> bool {
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let Some(mut rewind) = chat.question.rewind.clone() else { return false };
    let choice = match hit {
        Hit::Close | Hit::Escape if !rewind.in_flight() => {
            chat.question.rewind = None;
            return true;
        }
        Hit::Option(n) if rewind.choosing() => rewind.actions.as_ref().and_then(|a| a.choices.get(n).cloned()),
        _ => return false,
    };
    let (files, conversation) = match choice.as_deref() {
        Some(BOTH) => (true, true),
        Some(CONVERSATION) => (false, true),
        Some(CODE) => (true, false),
        _ => {
            chat.question.rewind = None;
            return true;
        }
    };
    let moved = rewind.json.as_ref().and_then(|json| moved_on(tab.pane.as_ref().unwrap(), json));
    if let Some(why) = busy(tab).or(moved) {
        // Nothing is sent: what the card was drawn for no longer holds.
        fail_with(&mut rewind, why, None);
    } else {
        let json = rewind.json.as_mut().expect("a JSON rewind");
        let st = tab.stream.as_mut().expect("a JSON tab");
        // Files are restored only after a new dry run says what the shown one said.
        let (body, what) = if files {
            (Request::RewindFiles { user_message_id: json.target.clone(), dry_run: true }, REWIND_PREVIEW)
        } else {
            (rewind_conversation(json), REWIND_CONVERSATION)
        };
        match st.session.rewind(body, now) {
            Some(id) => {
                st.flush();
                json.request = Some((id, what));
                json.chosen = files;
                json.then_conversation = files && conversation;
                rewind.stage = Stage::Asked;
                rewind.error = None;
            }
            None => fail_with(&mut rewind, NOT_AT_REST, None),
        }
    }
    tab.pane.as_mut().unwrap().chat.question.rewind = Some(rewind);
    true
}

fn rewind_conversation(json: &Json) -> Request {
    Request::RewindConversation { target: json.target.clone(), last_seen: json.last_seen.clone() }
}

/// Claude Code answered one of the rewind's requests.
pub(in crate::view::chat) fn reply(
    st: &mut crate::stream_tab::StreamTab,
    pane: &mut crate::view::Pane,
    now: Instant,
    request_id: &str,
    what: &'static str,
    result: Result<Value, String>,
) {
    // What the card was drawn for, as it holds now (read before the card is taken).
    let moved = pane.chat.question.rewind.as_ref().and_then(|r| moved_on(pane, r.json.as_ref()?));
    let background = background(pane);
    let chat = &mut pane.chat;
    let card = chat.question.rewind.clone();
    let ours = card.as_ref().and_then(|r| r.json.as_ref()?.request.as_ref()).is_some_and(|(id, _)| id == request_id);
    let Some(mut rewind) = card.filter(|_| ours) else {
        // An answer after its time: the card that waited for it, if it is still open, or none
        // (closed, or another card since).
        let late = chat
            .question
            .rewind
            .clone()
            .filter(|r| r.json.as_ref().and_then(|j| j.late.as_ref()).is_some_and(|(id, _)| id == request_id));
        return late_reply(chat, late, what, result);
    };
    let json = rewind.json.as_mut().expect("a JSON rewind");
    json.request = None;
    match what {
        REWIND_PREVIEW => {
            let key = preview_key(&result);
            let chosen = std::mem::take(&mut json.chosen);
            let same = json.preview.as_deref() == Some(key.as_str());
            json.preview = Some(key);
            if !chosen {
                offer(&mut rewind, result.as_ref().map_err(String::as_str));
            } else if !same {
                // The files changed since the card was drawn: shown again, nothing restored.
                offer(&mut rewind, result.as_ref().map_err(String::as_str));
                rewind.error = Some(PREVIEW_CHANGED);
            } else if let Some(why) = moved.or(background.then_some(BACKGROUND)) {
                fail_with(&mut rewind, why, None);
            } else {
                let body = Request::RewindFiles { user_message_id: json.target.clone(), dry_run: false };
                match st.session.rewind(body, now) {
                    Some(id) => {
                        st.flush();
                        json.request = Some((id, REWIND_FILES));
                    }
                    None => fail_with(&mut rewind, NOT_AT_REST, None),
                }
            }
        }
        REWIND_FILES => match &result {
            Ok(v) if v["canRewind"] == true => {
                json.files_restored = true;
                if !json.then_conversation {
                    chat.question.rewind = None;
                    chat.error = Some(FILES_RESTORED);
                    return;
                }
                if let Some(why) = moved {
                    fail_with(&mut rewind, FILES_ONLY_DONE, Some(why.to_owned()));
                    chat.question.rewind = Some(rewind);
                    return;
                }
                let body = rewind_conversation(json);
                match st.session.rewind(body, now) {
                    Some(id) => {
                        st.flush();
                        json.request = Some((id, REWIND_CONVERSATION));
                    }
                    None => fail_with(&mut rewind, FILES_ONLY_DONE, Some(NOT_AT_REST.to_owned())),
                }
            }
            Ok(v) => fail_with(&mut rewind, FILES_REFUSED, v["error"].as_str().map(str::to_owned)),
            Err(e) => fail_with(&mut rewind, FILES_REFUSED, Some(e.clone())),
        },
        _ => match &result {
            Ok(v) if v["rewound"] == true => {
                let files = json.files_restored;
                return rewound(chat, v, files);
            }
            refused => {
                let (reason, words) = match refused {
                    Ok(v) => (v["reason"].as_str().unwrap_or(""), v["error"].as_str().map(str::to_owned)),
                    Err(e) => ("", Some(e.clone())),
                };
                let why = match reason {
                    "turn_running" | "prompt_pending" | "commands_queued" | "state_changed" => NOT_AT_REST,
                    "stale_target" | "unseen_later_turn" => UNSEEN,
                    "target_not_found" => NOT_FOUND,
                    _ => REFUSED,
                };
                if json.files_restored {
                    let detail = format!("{} {}", why, words.unwrap_or_default());
                    fail_with(&mut rewind, FILES_ONLY_DONE, Some(detail.trim().to_owned()));
                } else {
                    fail_with(&mut rewind, why, words);
                }
            }
        },
    }
    chat.question.rewind = Some(rewind);
}

/// The conversation was rewound: the prompt's text back in the box, before the draft.
fn rewound(chat: &mut Chat, v: &Value, files: bool) {
    chat.question.rewind = None;
    if let Some(text) = v["prefillText"].as_str().filter(|t| !t.is_empty()) {
        crate::view::chat::stream::put_back(chat, text.to_owned());
    }
    chat.error = Some(if files { REWOUND_FILES } else { REWOUND });
}

/// The answer to a request the card already said got none, with that card if it is still open:
/// what Claude Code did is said, and nothing more is asked (a late files answer does not go on
/// to the conversation). A rewound conversation's text goes into the box only if the box is
/// empty; else it is kept one Ctrl+Z away, and the notice says so.
fn late_reply(chat: &mut Chat, card: Option<Rewind>, what: &'static str, result: Result<Value, String>) {
    match (what, &result) {
        (REWIND_FILES, Ok(v)) if v["canRewind"] == true => match card {
            Some(mut rewind) => {
                rewind.json.as_mut().expect("a JSON rewind").late = None;
                fail_with(&mut rewind, FILES_LATE, None);
                chat.question.rewind = Some(rewind);
            }
            None => chat.error = Some(FILES_LATE),
        },
        (REWIND_CONVERSATION, Ok(v)) if v["rewound"] == true => {
            if card.is_some() {
                chat.question.rewind = None;
            }
            let text = v["prefillText"].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
            chat.error = Some(match text {
                Some(text) if !chat.editor.text.trim().is_empty() => {
                    chat.editor.keep_as_undo(text);
                    REWOUND_LATE_KEPT
                }
                Some(text) => {
                    chat.editor.set(text);
                    REWOUND_LATE
                }
                None => REWOUND,
            });
        }
        // A preview, or a refusal: nothing changed; the card's words stand.
        _ => {
            if let Some(mut rewind) = card {
                rewind.json.as_mut().expect("a JSON rewind").late = None;
                chat.question.rewind = Some(rewind);
            }
        }
    }
}

/// A rewind request got no answer in time: the card says so; nothing is asked again. An answer
/// that still comes is said (`late_reply`).
pub(in crate::view::chat) fn no_reply(chat: &mut Chat, what: &'static str) {
    let Some(rewind) = chat.question.rewind.as_mut() else { return };
    let ours = rewind.json.as_ref().and_then(|j| j.request.as_ref()).is_some_and(|(_, w)| *w == what);
    if ours {
        let json = rewind.json.as_mut().expect("a JSON rewind");
        json.late = json.request.clone();
        fail_with(rewind, if what == REWIND_PREVIEW { NO_PREVIEW } else { NO_ANSWER }, None);
    }
}
