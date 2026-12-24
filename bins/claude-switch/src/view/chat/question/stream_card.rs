//! The card for a stream tab's request (`can_use_tool`): the same permission and question cards
//! the terminal path draws, filled from the request instead of the screen, and answered by the
//! request's id (docs/JSON-MODE.md, "Permission cards", "Questions"). A click on a request that
//! is no longer asked, or on a card painted before another request took its place, sends nothing.
//!
//! A request the conversation cannot show as its own card (a subagent's, whose call is in the
//! agent's file; one Chat could not read; one whose call the transcript does not show yet, the
//! card being paired with its call by `tool_use_id`) is drawn as the prompt card (`prompt.rs`),
//! built from the request alone. Each card answers the one request it was filled for. Only a
//! plain permission request is drawn so with its Yes: a question or a plan (`AskUserQuestion`,
//! `ExitPlanMode`) is answered on its own card, the form or the plan, so until that card shows
//! the prompt card offers only No (a Yes from the request alone would allow it with no answers).

use super::prompt::Prompt;
use super::{
    Card, Hit, Kind, Shown, answer_line, form, form_answers, is_plan, mark_form_missing, pending, press_form,
    running_call, tool_title,
};
use crate::tabs::Tab;
use crate::view::chat::Chat;
use crate::view::model::Model;
use claude_switch_core::transcript::{ItemKind, LaunchKind, ToolCard, ToolState};
use claude_switch_stream::session::Session;
use claude_switch_stream::wire::{Ask, Raw, Request, Suggestion};
use std::time::Instant;

const QUESTION_TOOL: &str = "AskUserQuestion";
/// The tools whose request is answered on a card of their own (a question's form, a plan),
/// never by a Yes from the request alone.
const FORM_TOOLS: [&str; 2] = [QUESTION_TOOL, "ExitPlanMode"];
const FORM_WAITS: &str = "Chat could not read what it asks, so only No is offered (it declines).";
pub(crate) const OPEN_TERMINAL: &str = "There is no terminal behind a JSON tab: answer here, or Stop.";
const UNREADABLE: &str = "Claude Code asked something Chat could not read";

/// The request the card answers: the oldest one of the main conversation that could be read.
fn main_ask(session: &Session) -> Option<&Ask> {
    session.asks().find(|a| a.agent_id.is_none() && a.unreadable.is_none())
}

/// A request the transcript cannot show as a card of its own: a subagent's, or one Chat could not
/// read. The oldest first.
fn other_ask(session: &Session) -> Option<&Ask> {
    session.asks().find(|a| a.agent_id.is_some() || a.unreadable.is_some())
}

/// What a request's input is about: the command lines, file path, address, or raw JSON.
fn summary_lines(ask: &Ask) -> Vec<String> {
    let input = ask.input_value();
    let field = ["command", "file_path", "notebook_path", "path", "url", "pattern", "query"]
        .iter()
        .find_map(|k| input.get(*k).and_then(|v| v.as_str()).map(|v| (*k, v.to_owned())));
    let text = match field {
        Some(("command", c)) => format!("$ {c}"),
        Some((_, v)) => v,
        None if input.as_object().is_some_and(|o| o.is_empty()) || input.is_null() => return Vec::new(),
        None => input.to_string(),
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if lines.len() > super::MAX_WELL_LINES {
        lines.truncate(super::MAX_WELL_LINES);
    }
    lines
}

/// A question or a plan: answered only on its own card.
fn form_tool(ask: &Ask) -> bool {
    FORM_TOOLS.contains(&ask.tool.as_str())
}

/// Resolves a stream `agent_id` to the subagent's human-readable name from the transcript's
/// sidecar (`agent_type`, else `description`, else the raw id).
fn subagent_label(agent_id: &str, model: &Model) -> String {
    model
        .agents
        .iter()
        .find(|a| a.id == agent_id)
        .and_then(|a| {
            a.agent_type
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| a.description.as_deref().filter(|s| !s.trim().is_empty()))
        })
        .unwrap_or(agent_id)
        .to_owned()
}

/// The card for [`other_ask`], drawn as the prompt card: who asks, for what, and the same choices
/// as a permission card. An unreadable request, a question and a plan offer only No.
fn prompt_of(ask: &Ask, model: &Model) -> Prompt {
    if let Some(why) = ask.unreadable {
        return Prompt {
            rows: vec![format!("{UNREADABLE} ({why})."), "It is never allowed from here; No declines it.".to_owned()],
            question: "Decline this request?".to_owned(),
            choices: vec!["No".to_owned()],
            whole: true,
            subagent: None,
        };
    }
    let subagent = ask.agent_id.as_deref().map(|id| subagent_label(id, model));
    let mut rows = Vec::new();
    if form_tool(ask) {
        let what = if ask.tool == QUESTION_TOOL { "Claude asks a question." } else { "Claude asks to approve a plan." };
        rows.push(what.to_owned());
        rows.push(FORM_WAITS.to_owned());
        return Prompt {
            rows,
            question: "Decline it?".to_owned(),
            choices: vec!["No".to_owned()],
            whole: true,
            subagent,
        };
    }
    rows.push(ask.title.clone().or_else(|| ask.display.clone()).unwrap_or_else(|| ask.tool.clone()));
    rows.extend(ask.description.clone().filter(|d| !d.is_empty()));
    rows.extend(summary_lines(ask));
    rows.extend(ask.blocked_path.as_ref().map(|p| format!("Outside the allowed folders: {p}")));
    rows.extend(ask.reason.clone().filter(|r| !r.is_empty()));
    Prompt {
        rows,
        question: "Do you want to proceed?".to_owned(),
        choices: picks(ask).into_iter().map(|(words, _)| words).collect(),
        whole: true,
        subagent,
    }
}

/// The choices of a permission card, in order, and what each one does: allow (with the
/// suggestion at that index granted), or deny.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pick {
    Allow,
    Grant(usize),
    Deny,
}

fn destination(d: &str) -> &'static str {
    match d {
        "session" => "for this session",
        "localSettings" => "in this project, for you",
        "projectSettings" => "in this project",
        "userSettings" => "everywhere, for you",
        _ => "",
    }
}

/// Each suggestion Chat understands as its own choice, its scope in words; one it does not
/// understand is not offered.
fn picks(ask: &Ask) -> Vec<(String, Pick)> {
    let mut out = vec![("Yes".to_owned(), Pick::Allow)];
    for (i, s) in ask.suggestions.iter().enumerate() {
        let words = match s {
            Suggestion::SetMode { mode, destination: d, .. } if mode == "acceptEdits" => {
                format!("Yes, and allow edits {}", destination(d))
            }
            Suggestion::AddRules { rules, behavior, destination: d, .. } if behavior == "allow" => {
                let what: Vec<String> = rules
                    .iter()
                    .map(|(tool, content)| match content {
                        Some(c) => format!("{tool}({c})"),
                        None => tool.clone(),
                    })
                    .collect();
                format!("Yes, and don't ask again for {} {}", what.join(", "), destination(d))
            }
            Suggestion::AddDirectories { directories, destination: d, .. } => {
                format!("Yes, and allow access to {} {}", directories.join(", "), destination(d))
            }
            _ => continue,
        };
        out.push((words.trim_end().to_owned(), Pick::Grant(i)));
    }
    out.push(("No".to_owned(), Pick::Deny));
    out
}

/// The transcript's running call a request is for: its own call by `tool_use_id` (a second
/// identical call is another card), else, for a request without one, the pending call.
fn paired<'a>(model: &'a Model, ask: &Ask) -> Option<super::Pending<'a>> {
    match &ask.tool_use_id {
        Some(id) => running_call(model, id),
        None => pending(model),
    }
}

/// The id a request's card is kept under: its call's, else (never seen) its own.
fn call_id(ask: &Ask) -> String {
    ask.tool_use_id.clone().unwrap_or_else(|| ask.request_id.clone())
}

/// A question or a plan built from its request's own input, for when the transcript does not
/// show the call (seen live, 2026-12-07: the card stayed on "only No" for good). The request
/// carries everything the card needs; `None` when its input cannot be read as one.
fn request_tool(ask: &Ask) -> Option<ItemKind> {
    if !form_tool(ask) {
        return None;
    }
    let card = claude_switch_core::transcript::ToolCard::from_input(&ask.tool, &ask.input_value())?;
    Some(ItemKind::Tool {
        id: call_id(ask),
        name: ask.tool.clone(),
        summary: super::REQUEST_SUMMARY.to_owned(),
        file_path: None,
        state: ToolState::Running,
        duration_ms: None,
        pictures: vec![],
        subagent: None,
        denial: None,
        card: Some(card),
    })
}

/// Fills the card from the session's requests. Whether the card changed.
pub(in crate::view::chat) fn sync(chat: &mut Chat, model: &Model, session: &Session) -> bool {
    let card = &mut chat.question;
    let json_changed = !std::mem::replace(&mut card.json, true);
    let main = main_ask(session);
    // The call drawn from the request alone, when the transcript does not show it.
    let built = main.filter(|ask| paired(model, ask).is_none()).and_then(request_tool);
    let tool_changed = card.stream_tool != built;
    card.stream_tool = built;
    let card_ref: &super::Card = card;
    let wanted = main.and_then(|ask| {
        let p = paired(model, ask).or_else(|| super::request_call(card_ref, &call_id(ask)))?;
        match p.kind {
            Kind::Question(_) if ask.tool == QUESTION_TOOL => Some((p.item.offset, None)),
            Kind::Tool(kind) if ask.tool != QUESTION_TOOL => {
                let question = if is_plan(kind) { "Approve this plan?" } else { "Do you want to proceed?" };
                let title = ask.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| tool_title(kind));
                let choices: Vec<String> = picks(ask).into_iter().map(|(words, _)| words).collect();
                let deny = Some(choices.len() - 1);
                let shown = Shown {
                    question: question.to_owned(),
                    body: vec![title],
                    choices,
                    deny,
                    amend: false,
                    matched: true,
                };
                Some((p.item.offset, Some(shown)))
            }
            _ => None,
        }
    });
    let (answerable, approval, shown) = match wanted {
        Some((offset, shown)) => (Some(offset), shown.is_some(), shown),
        None => (None, false, None),
    };
    // The call the card shows and answers for: the request's own, by its id.
    let call = answerable.and(main).and_then(|ask| match &ask.tool_use_id {
        Some(id) => Some(id.clone()),
        None => card.stream_tool.is_some().then(|| call_id(ask)),
    });
    // A request the conversation's card cannot show waits behind that card, as the prompt card:
    // the conversation's own request whose call the transcript does not show (yet), else a
    // subagent's or an unreadable one.
    let other = if answerable.is_none() { main.or_else(|| other_ask(session)) } else { None };
    let prompt = other.map(|ask| prompt_of(ask, model));
    // The request a click on the card answers: a card that looks the same for another request
    // is another card (its revision changes, so a click painted for the first sends nothing).
    let request = match (answerable, other) {
        (Some(_), _) => main.map(|a| a.request_id.clone()),
        (None, Some(a)) => Some(a.request_id.clone()),
        (None, None) => None,
    };
    let background_changed = sync_background(card, model, session) || json_changed;
    if !tool_changed
        && card.answerable == answerable
        && card.approval == approval
        && card.shown == shown
        && card.prompt == prompt
        && card.stream_request == request
        && card.stream_call == call
    {
        return background_changed;
    }
    let same_request = request.is_some() && card.stream_request == request;
    let prompt_changed = card.prompt != prompt || !same_request;
    card.stream_request = request.clone();
    card.stream_call = call;
    card.answerable = answerable;
    card.approval = approval;
    card.shown = shown.clone();
    card.prompt = prompt.clone();
    if prompt_changed {
        card.prompt_view = Default::default();
    }
    card.sync_card_key(match request {
        Some(request) => super::CardKey::Stream { request, prompt, shown },
        None => super::CardKey::None,
    });
    changed(card, !same_request);
    if let Some(Kind::Question(Some(questions))) = super::card_call(card, model).map(|p| p.kind)
        && form(questions)
    {
        let questions = questions.to_vec();
        card.fit_form(&questions);
    }
    true
}

/// The background controls of a JSON tab: "Run in background" on the running shell call (the
/// only pending call of the turn, nothing asked), and a stop for each background shell and agent
/// the transcript shows running, by Claude Code's task id. Whether they changed.
fn sync_background(card: &mut Card, model: &Model, session: &Session) -> bool {
    let shell = (session.turn().is_some() && main_ask(session).is_none())
        .then(|| pending(model))
        .flatten()
        .filter(|p| p.alone)
        .and_then(|p| match p.kind {
            Kind::Tool(ItemKind::Tool { name, card: Some(ToolCard::Shell { command, .. }), .. }) => {
                Some(super::background::Shell {
                    item: p.item,
                    tool: name.clone(),
                    command: super::screens::collapse(command.lines().next().unwrap_or_default()),
                })
            }
            _ => None,
        });
    if card.background_step.as_ref().is_some_and(|(s, _, _)| shell.as_ref().is_none_or(|now| now.item != s.item)) {
        // The call ended or moved to the background: nothing is on its way any more.
        card.background_step = None;
    }
    let mut offers: Vec<super::background::AgentOffer> = Vec::new();
    for s in model.shells.iter().filter(|s| !s.is_monitor() && model.shell_running(s)) {
        offers.push(task_offer("Shell", super::screens::collapse(s.command.lines().next().unwrap_or_default()), &s.id));
    }
    for l in model.launched.iter().filter(|l| l.open && l.end.is_none() && l.kind == LaunchKind::Agent) {
        let agent = model.agents.iter().find(|a| a.id == l.id && a.end.is_none());
        let Some(agent) = agent else { continue };
        let name = agent.agent_type.clone().unwrap_or_else(|| "Agent".into());
        offers.push(task_offer(&name, agent.description.clone().unwrap_or_default(), &l.id));
    }
    card.stopping_tasks.retain(|id| offers.iter().any(|o| o.task.as_deref() == Some(id.as_str())));
    for o in &mut offers {
        o.stopping = o.task.as_ref().is_some_and(|id| card.stopping_tasks.contains(id));
    }
    if card.background == shell && card.agents == offers {
        return false;
    }
    card.background = shell;
    card.agents = offers;
    card.revision += 1;
    card.laid = None;
    card.relayout = true;
    true
}

fn task_offer(name: &str, description: String, task: &str) -> super::background::AgentOffer {
    super::background::AgentOffer {
        name: name.to_owned(),
        description,
        row: 0,
        task: Some(task.to_owned()),
        stopping: false,
    }
}

/// "Run in background" (`background_tasks` with the call's id: Claude Code's Ctrl+B by request)
/// and Stop on one background shell or agent (`stop_task` by its id). Whether something went.
fn press_background(
    st: &mut crate::stream_tab::StreamTab,
    card: &mut Card,
    model: &Model,
    hit: Hit,
    now: Instant,
) -> bool {
    if st.session.hold().is_some_and(|h| h != claude_switch_stream::session::Hold::Asked) {
        return false;
    }
    match hit {
        Hit::Background => {
            let Some(shell) = card.background.clone().filter(|_| card.background_step.is_none()) else { return false };
            let Some(item) = model.items.get(&shell.item) else { return false };
            let ItemKind::Tool { id, state: ToolState::Running, .. } = &item.kind else { return false };
            st.session.request(Request::BackgroundTasks { tool_use_id: Some(id.clone()) }, now);
            card.background_step = Some((shell, now + REQUEST_WAIT, 0));
            true
        }
        Hit::StopAgent(i) => {
            // The task the row was painted for, if it is still offered and not being stopped.
            let Some(task) = card.painted_tasks.get(i).cloned().flatten() else { return false };
            let Some(offer) = card.agents.iter_mut().find(|a| a.task.as_deref() == Some(task.as_str())) else {
                return false;
            };
            if offer.stopping {
                return false;
            }
            offer.stopping = true;
            st.session.request(Request::StopTask { task_id: task.clone() }, now);
            card.stopping_tasks.push(task);
            true
        }
        _ => false,
    }
}

/// A background request Claude Code refused or never answered: its control is offered again, and
/// the card says what did not happen.
pub(in crate::view::chat) fn background_failed(chat: &mut Chat, what: &str) {
    let card = &mut chat.question;
    let error = match what {
        "run in background" => {
            card.background_step = None;
            NOT_BACKGROUND
        }
        "stop a task" => {
            card.stopping_tasks.clear();
            NOT_STOPPED
        }
        _ => return,
    };
    for a in &mut card.agents {
        a.stopping = false;
    }
    card.error = Some(error);
    card.revision += 1;
    card.laid = None;
    card.relayout = true;
}

const NOT_BACKGROUND: &str = "Claude Code did not move the command to the background.";
const NOT_STOPPED: &str = "Claude Code did not stop the task.";

/// How long "Run in background" stays on its way without the call moving.
const REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

fn changed(card: &mut Card, reset_form: bool) {
    card.revision += 1;
    card.laid = None;
    card.relayout = true;
    card.error = None;
    if reset_form {
        card.well_scroll = 0.0;
        card.well_expanded = false;
        card.well_rect = None;
        card.well_over = 0.0;
        card.form = Default::default();
        // Typed for the request that is gone: never the start of the next one's answer.
        card.field = Default::default();
    }
}

/// The input a question's answer sends: the request's own input plus `answers`, keyed by the
/// question's text (seen: 2.1.333).
fn answered(ask: &Ask, question: &str, answer: &str) -> Option<Raw> {
    answered_all(ask, [(question.to_owned(), answer.to_owned())])
}

/// The same for several questions; several choices of one question are its labels joined by
/// ", " (seen: 2.1.333, "Apple, Plum").
fn answered_all(ask: &Ask, answers: impl IntoIterator<Item = (String, String)>) -> Option<Raw> {
    let mut input = ask.input_value();
    let answers: serde_json::Map<String, serde_json::Value> =
        answers.into_iter().map(|(q, a)| (q, serde_json::Value::String(a))).collect();
    input.as_object_mut()?.insert("answers".into(), serde_json::Value::Object(answers));
    Raw::from_text(&input.to_string())
}

/// A click or key on a stream tab's card.
pub(in crate::view::chat) fn press(tab: &mut Tab, now: Instant, hit: Hit) -> bool {
    let Tab { stream, pane, .. } = tab;
    let (Some(st), Some(pane)) = (stream.as_mut(), pane.as_mut()) else { return false };
    let card = &mut pane.chat.question;
    card.expire_cooldown(now);
    if card.press_blocked_by_cooldown(hit, now) {
        card.cooling_notice = true;
        return true;
    }
    card.focus_notice = false;
    match hit {
        Hit::Field => {
            pane.chat.focus_question_field(None);
            return true;
        }
        Hit::FormField(qi) => {
            if let Some(Kind::Question(Some(questions))) = super::card_call(card, &pane.model).map(|p| p.kind)
                && form(questions)
            {
                let questions = questions.to_vec();
                card.fit_form(&questions);
            }
            pane.chat.focus_question_field(Some(qi));
            return true;
        }
        Hit::Open => {
            card.error = Some(OPEN_TERMINAL);
            return true;
        }
        Hit::ToggleWell => {
            card.toggle_well();
            return true;
        }
        Hit::More => return card.prompt_more(),
        Hit::Preview(_) | Hit::CopyPreview(_) => return false,
        _ => {}
    }
    if card.prompt.is_some() && matches!(hit, Hit::Option(_)) && card.prompt_view.painted_unready() {
        card.error = Some(card.prompt_view.block_reason());
        return true;
    }
    // A click (or Esc, or Close) on what was painted before the card changed (another request,
    // task or call took its place) answers nothing.
    let stale = card.painted_revision.is_some_and(|(revision, _)| revision != card.revision);
    if let Hit::Background | Hit::StopAgent(_) = hit {
        if !stale && press_background(st, card, &pane.model, hit, now) {
            st.flush();
        }
        return true;
    }
    // The request the card was filled for; gone (answered, withdrawn) means nothing to answer.
    let Some(ask) = card.stream_request.as_deref().and_then(|id| st.session.ask(id)).cloned() else { return false };
    let sent = if card.answerable.is_none() {
        match press_other(st, &ask, hit, stale) {
            Some(sent) => sent,
            None => return false,
        }
    } else {
        match press_main(st, card, &pane.model, &ask, hit, stale) {
            Some(sent) => sent,
            None => return true,
        }
    };
    if sent {
        st.flush();
        card.focus = false;
        card.focus_target = None;
        let _ = now;
        changed(card, true);
    }
    true
}

/// A click on the prompt card, for `ask` (one of [`other_ask`]'s). `None` when nothing is taken.
fn press_other(st: &mut crate::stream_tab::StreamTab, ask: &Ask, hit: Hit, stale: bool) -> Option<bool> {
    let id = ask.request_id.clone();
    Some(match hit {
        Hit::Option(_) | Hit::Escape | Hit::Close if stale => false,
        // Only No is offered: never allowed from here.
        Hit::Option(_) if ask.unreadable.is_some() || form_tool(ask) => st.session.deny(&id, None),
        Hit::Option(i) => match picks(ask).get(i).map(|(_, pick)| *pick) {
            Some(Pick::Allow) => st.session.allow(&id, &[]),
            Some(Pick::Grant(s)) => st.session.allow(&id, &[s]),
            Some(Pick::Deny) => st.session.deny(&id, None),
            None => false,
        },
        Hit::Escape | Hit::Close => st.session.deny(&id, None),
        _ => false,
    })
}

/// A click or key on the conversation's own card for `ask`. `None`: taken, nothing sent (a
/// form's page turned, an answer missing, a stale click).
fn press_main(
    st: &mut crate::stream_tab::StreamTab,
    card: &mut Card,
    model: &Model,
    ask: &Ask,
    hit: Hit,
    stale: bool,
) -> Option<bool> {
    let id = ask.request_id.clone();
    let typed = card.field.text().trim().to_owned();
    if stale
        && matches!(
            hit,
            Hit::Option(_) | Hit::FormOption(_, _) | Hit::Deny | Hit::Answer | Hit::Submit | Hit::Escape | Hit::Close
        )
    {
        return None;
    }
    let sent = if ask.tool == QUESTION_TOOL {
        let Some(Kind::Question(Some(questions))) = super::card_call(card, model).map(|p| p.kind) else {
            return Some(false);
        };
        let questions = questions.to_vec();
        let first = questions.first()?.clone();
        if form(&questions) {
            // Several questions, or several choices: all questions are shown on one card and
            // picks stay in the card until Submit, then go as one answer per question.
            return match hit {
                Hit::FormOption(_, _) | Hit::Option(_) | Hit::Answer | Hit::Submit => {
                    card.fit_form(&questions);
                    if hit != Hit::Submit && hit != Hit::Answer {
                        press_form(card, hit, &questions);
                        return None;
                    }
                    match form_answers(&questions, &card.form) {
                        Ok(answers) => {
                            let lines =
                                questions.iter().zip(&answers).map(|(q, a)| (q.question.clone(), answer_line(q, a)));
                            Some(answered_all(ask, lines).is_some_and(|input| st.session.allow_with(&id, input)))
                        }
                        Err((bad_qi, error)) => {
                            mark_form_missing(&questions, &mut card.form, bad_qi);
                            card.error = Some(error);
                            card.scroll_question_into_view(bad_qi);
                            None
                        }
                    }
                }
                Hit::Escape | Hit::Close => Some(st.session.deny(&id, None)),
                _ => Some(false),
            };
        }
        match hit {
            Hit::Option(i) => {
                let option = first.options.get(i)?;
                answered(ask, &first.question, &option.label).is_some_and(|input| st.session.allow_with(&id, input))
            }
            Hit::Answer if !typed.is_empty() => {
                answered(ask, &first.question, &typed).is_some_and(|input| st.session.allow_with(&id, input))
            }
            Hit::Escape | Hit::Close => st.session.deny(&id, None),
            _ => return Some(false),
        }
    } else {
        let picks = picks(ask);
        match hit {
            Hit::Option(i) => match picks.get(i).map(|(_, pick)| *pick) {
                Some(Pick::Allow) => st.session.allow(&id, &[]),
                Some(Pick::Grant(s)) => st.session.allow(&id, &[s]),
                Some(Pick::Deny) => st.session.deny(&id, None),
                None => return Some(false),
            },
            // "No, and tell Claude what to do instead": the user's words, as typed; empty is a
            // plain No.
            Hit::Deny => st.session.deny(&id, Some(&typed)),
            Hit::Escape | Hit::Close => st.session.deny(&id, None),
            _ => return Some(false),
        }
    };
    Some(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_stream::wire::{Incoming, parse};

    fn ask(line: &str) -> Ask {
        match parse(line) {
            Incoming::Ask(a) => *a,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn each_understood_suggestion_is_its_own_choice_with_its_scope() {
        let a = ask(
            r#"{"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"mkdir x"},"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"mkdir x"}],"behavior":"allow","destination":"localSettings"},{"type":"addDirectories","directories":["C:\\w"],"destination":"session"},{"type":"setMode","mode":"acceptEdits","destination":"session"},{"type":"setMode","mode":"bypassPermissions","destination":"session"},{"type":"new"}]}}"#,
        );
        let p = picks(&a);
        let words: Vec<&str> = p.iter().map(|(w, _)| w.as_str()).collect();
        assert_eq!(
            words,
            [
                "Yes",
                "Yes, and don't ask again for Bash(mkdir x) in this project, for you",
                "Yes, and allow access to C:\\w for this session",
                "Yes, and allow edits for this session",
                "No"
            ]
        );
        assert_eq!(p[3].1, Pick::Grant(2), "the grant is the request's own suggestion");
        assert_eq!(p.last().unwrap().1, Pick::Deny);
    }

    #[test]
    fn a_question_is_answered_with_the_request_input_and_its_answers() {
        let a = ask(
            r#"{"type":"control_request","request_id":"q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Pick a colour","options":[{"label":"Red"}]}]},"requires_user_interaction":true}}"#,
        );
        let input = answered(&a, "Pick a colour", "Red").unwrap();
        assert_eq!(
            input.get(),
            r#"{"questions":[{"question":"Pick a colour","options":[{"label":"Red"}]}],"answers":{"Pick a colour":"Red"}}"#
        );
    }

    #[test]
    fn a_subagent_request_shows_who_asks_and_what_with_the_same_choices() {
        let a = ask(
            r#"{"type":"control_request","request_id":"s","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"agent_id":"a1b2","description":"List files"}}"#,
        );
        let (mut app, tab, _) = app(vec![]);
        let model = &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model;
        let p = prompt_of(&a, model);
        assert_eq!(p.subagent.as_deref(), Some("a1b2"));
        assert_eq!(p.rows, ["Bash", "List files", "$ ls"]);
        assert_eq!(p.choices, ["Yes", "No"]);
        assert!(p.whole);

        // When the transcript sidecar knows the subagent's type, the badge shows its name.
        model.agents.push(claude_switch_core::transcript::Subagent {
            id: "a1b2".into(),
            agent_type: Some("Explore".into()),
            description: Some("Check files".into()),
            ..Default::default()
        });
        let p_named = prompt_of(&a, model);
        assert_eq!(p_named.subagent.as_deref(), Some("Explore"));

        let unreadable = prompt_of(&Ask::unreadable("u".into(), "no tool name"), model);
        assert_eq!(unreadable.choices, ["No"], "never allowed");
        assert_eq!(unreadable.subagent, None);
    }

    use crate::state::AppState;
    use crate::stream_tab::StreamTab;
    use claude_switch_core::transcript::{Item, ItemId, ItemKind, Question, QuestionOption, ToolCard, ToolState};
    use claude_switch_stream::child::Link;
    use claude_switch_stream::fake::Fake;
    use claude_switch_stream::wire::{Answer, Outgoing};
    use std::sync::Arc;

    const AT: u64 = 100;

    fn q(text: &str, multi_select: bool) -> Question {
        let option =
            |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
        Question {
            header: text.into(),
            question: text.into(),
            options: vec![option("Apple"), option("Plum"), option("Pear")],
            multi_select,
        }
    }

    /// A stream tab over a fake process whose conversation waits on `questions`.
    fn app(questions: Vec<Question>) -> (AppState, u64, Arc<Fake>) {
        let mut app = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        let root = std::env::temp_dir();
        let mut pane = app.new_session_pane(crate::view::model::Source::File(root.join("question.jsonl")), root);
        pane.chat.enabled = true;
        let kind = ItemKind::Tool {
            id: "toolu_1".into(),
            name: QUESTION_TOOL.into(),
            summary: QUESTION_TOOL.into(),
            file_path: None,
            state: ToolState::Running,
            duration_ms: None,
            pictures: vec![],
            subagent: None,
            denial: None,
            card: Some(ToolCard::Questions(questions)),
        };
        pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
        pane.model.chat.prompt = Some(10);
        pane.model.chat.latest = Some((AT, claude_switch_core::transcript::ChatPhase::Active));
        pane.model.chat.pending = Some(AT);
        let fake = Arc::new(Fake::new());
        let link: Arc<dyn Link + Sync> = fake.clone();
        let mut term = crate::term::Term::empty((70, 24));
        term.program = Some(link.clone());
        let new = crate::tabs::NewTab { label: "Q".into(), color: [0; 3], session: None, account: None };
        let tab = app.tabs.open(new, term);
        let t = app.tabs.get_mut(tab).unwrap();
        t.pane = Some(pane);
        t.stream = Some(StreamTab::new(link, Some("s".into()), None));
        (app, tab, fake)
    }

    fn feed(app: &mut AppState, tab: u64, fake: &Fake, line: &str) {
        fake.push(line);
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        fake.take_sent();
    }

    fn press_on(app: &mut AppState, tab: u64, hit: Hit) -> bool {
        press(app.tabs.get_mut(tab).unwrap(), Instant::now(), hit)
    }

    fn allowed(fake: &Fake) -> Option<(String, serde_json::Value)> {
        fake.take_sent().into_iter().find_map(|o| match o {
            Outgoing::Answer { request_id, answer: Answer::Allow { input, .. } } => Some((request_id, input.value())),
            _ => None,
        })
    }

    const READY: &str = r#"{"type":"control_response","response":{"subtype":"success","request_id":"cs-1","response":{"claude_code_version":"2.1.333"}}}"#;

    #[test]
    fn a_form_with_several_choices_and_questions_goes_as_one_answer_per_question() {
        let (mut app, tab, fake) = app(vec![q("Fruits?", true), q("One more?", false)]);
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"f1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Fruits?","multiSelect":true},{"question":"One more?"}]}}}"#;
        feed(&mut app, tab, &fake, ask);
        assert!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.question.answerable.is_some());
        for hit in [Hit::FormOption(0, 0), Hit::FormOption(0, 1), Hit::FormOption(1, 2)] {
            assert!(press_on(&mut app, tab, hit));
            assert!(allowed(&fake).is_none(), "nothing is sent before Submit");
        }
        assert!(press_on(&mut app, tab, Hit::Submit));
        let (id, input) = allowed(&fake).expect("the answers");
        assert_eq!(id, "f1");
        assert_eq!(input["answers"], serde_json::json!({"Fruits?": "Apple, Plum", "One more?": "Pear"}));
        assert_eq!(input["questions"][0]["question"], "Fruits?", "the request's own input, kept");
    }

    #[test]
    fn a_form_submitted_with_a_question_unanswered_sends_nothing_and_marks_it_missing() {
        let (mut app, tab, fake) = app(vec![q("Fruits?", true), q("One more?", false)]);
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"f1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[]}}}"#;
        feed(&mut app, tab, &fake, ask);
        press_on(&mut app, tab, Hit::FormOption(0, 0));
        press_on(&mut app, tab, Hit::Submit);
        assert!(allowed(&fake).is_none());
        let card = &app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.question;
        assert_eq!(card.form.missing, [false, true], "the unanswered question is marked missing");
        assert!(card.error.is_some());
    }

    #[test]
    fn a_subagent_request_is_a_card_of_its_own_answered_by_its_id() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"a1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"agent_id":"t1"}}"#;
        feed(&mut app, tab, &fake, ask);
        let chat = &app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat;
        assert_eq!(chat.question.prompt.as_ref().and_then(|p| p.subagent.as_deref()), Some("t1"));
        assert_eq!(chat.stream_gate.map(|g| g.0), Some(crate::view::chat::Gate::Ready), "the composer is free");
        assert!(press_on(&mut app, tab, Hit::Option(0)));
        assert_eq!(allowed(&fake).map(|a| a.0).as_deref(), Some("a1"));
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        assert!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.question.prompt.is_none(), "the card goes");
    }

    #[test]
    fn an_unreadable_request_offers_only_no_and_a_stale_click_sends_nothing() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        feed(
            &mut app,
            tab,
            &fake,
            r#"{"type":"control_request","request_id":"u1","request":{"subtype":"can_use_tool"}}"#,
        );
        let card = &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question;
        assert_eq!(card.prompt.as_ref().map(|p| p.choices.clone()), Some(vec!["No".to_owned()]));
        card.painted_revision = Some((card.revision.wrapping_sub(1), 0));
        press_on(&mut app, tab, Hit::Option(0));
        assert!(fake.take_sent().is_empty(), "painted for another card: nothing");
        press_on(&mut app, tab, Hit::Escape);
        press_on(&mut app, tab, Hit::Close);
        assert!(fake.take_sent().is_empty(), "nor Esc or Close: they would deny a request not seen");
        let card = &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question;
        card.painted_revision = Some((card.revision, 0));
        press_on(&mut app, tab, Hit::Option(0));
        let denied = fake.take_sent().into_iter().any(
            |o| matches!(o, Outgoing::Answer { ref request_id, answer: Answer::Deny { .. } } if request_id == "u1"),
        );
        assert!(denied);
    }

    fn denied(fake: &Fake, id: &str) -> bool {
        fake.take_sent()
            .into_iter()
            .any(|o| matches!(o, Outgoing::Answer { ref request_id, answer: Answer::Deny { .. } } if request_id == id))
    }

    /// The labels of the card's foot as laid out (painted once).
    fn foot(app: &mut AppState, tab: u64) -> Vec<Hit> {
        let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
        pane.chat.layout.box_frame = mdshared_ui::gfx::Rect::new(0.0, 400.0, 700.0, 80.0);
        super::super::place(&mut pane.chat, &pane.model);
        paint(app, tab);
        let card = card(app, tab);
        let mut hits: Vec<Hit> = Vec::new();
        for part in card.laid.iter().flatten() {
            match part {
                super::super::cards::Part::Foot { right, .. } | super::super::cards::Part::FormFoot { right, .. } => {
                    hits.extend(right.iter().map(|(_, h)| *h));
                }
                _ => {}
            }
        }
        hits
    }

    #[test]
    fn a_question_whose_call_is_not_in_the_transcript_is_its_form_from_the_request_alone() {
        // The old stuck case (owner, 2026-12-07): the call never shows in the transcript while
        // its request waits. The card is the question itself, answered through the request.
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"q2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Later?","header":"When","options":[{"label":"Today","description":""},{"label":"Tomorrow","description":""}],"multiSelect":false}]},"tool_use_id":"toolu_2"}}"#;
        feed(&mut app, tab, &fake, ask);
        assert!(card(&app, tab).prompt.is_none(), "not the placeholder with only No");
        assert!(card(&app, tab).answerable.is_some());
        let hits = foot(&mut app, tab);
        assert!(!hits.contains(&Hit::Open), "no terminal in a JSON tab: {hits:?}");
        assert!(press_on(&mut app, tab, Hit::Option(1)));
        let (id, input) = allowed(&fake).expect("the answer");
        assert_eq!((id.as_str(), &input["answers"]), ("q2", &serde_json::json!({"Later?": "Tomorrow"})));
        assert_eq!(input["questions"][0]["question"], "Later?", "the request's own input, kept");
    }

    #[test]
    fn text_typed_for_a_withdrawn_question_is_not_in_the_next_ones_field() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = |id: &str, question: &str| {
            format!(
                r#"{{"type":"control_request","request_id":"{id}","request":{{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{{"questions":[{{"question":"{question}","header":"H","options":[{{"label":"Today","description":""}},{{"label":"Tomorrow","description":""}}],"multiSelect":false}}]}},"tool_use_id":"toolu_{id}"}}}}"#
            )
        };
        feed(&mut app, tab, &fake, &ask("a", "When?"));
        let field = |app: &mut AppState| {
            let chat = &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat;
            chat.question.field.text().to_owned()
        };
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question.field.set_text("Next week");
        // The same request read again keeps what is typed.
        feed(&mut app, tab, &fake, r#"{"type":"keep_alive"}"#);
        assert_eq!(field(&mut app), "Next week");
        feed(&mut app, tab, &fake, r#"{"type":"control_cancel_request","request_id":"a"}"#);
        feed(&mut app, tab, &fake, &ask("b", "Delete it?"));
        assert!(card(&app, tab).answerable.is_some());
        assert_eq!(field(&mut app), "");
        press_on(&mut app, tab, Hit::Answer);
        assert!(allowed(&fake).is_none(), "the old text answers nothing");
    }

    #[test]
    fn a_form_from_the_request_alone_takes_several_choices_and_other_text() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"f2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Fruits?","header":"Fruit","options":[{"label":"Apple","description":""},{"label":"Plum","description":""}],"multiSelect":true},{"question":"Why?","header":"Why","options":[{"label":"Taste","description":""},{"label":"Price","description":""}],"multiSelect":false}]},"tool_use_id":"toolu_f"}}"#;
        feed(&mut app, tab, &fake, ask);
        assert!(card(&app, tab).prompt.is_none() && card(&app, tab).answerable.is_some());
        for hit in [Hit::FormOption(0, 0), Hit::FormOption(0, 1)] {
            assert!(press_on(&mut app, tab, hit));
            assert!(allowed(&fake).is_none(), "nothing is sent before Submit");
        }
        // Per-question "Other" text on question 1 (single-choice) works alongside checkboxes on question 0.
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question.form.fields[1].set_text("Freshness");
        assert!(press_on(&mut app, tab, Hit::Submit));
        let (id, input) = allowed(&fake).expect("the answers");
        assert_eq!(id, "f2");
        assert_eq!(input["answers"], serde_json::json!({"Fruits?": "Apple, Plum", "Why?": "Freshness"}));
    }

    #[test]
    fn a_plan_whose_call_is_not_in_the_transcript_shows_the_plan_and_is_approved_through_its_request() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let plan = r#"{"type":"control_request","request_id":"p1","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"1. Parse\n2. Print"},"tool_use_id":"toolu_9"}}"#;
        feed(&mut app, tab, &fake, plan);
        let c = card(&app, tab);
        assert!(c.prompt.is_none(), "the plan card, not the placeholder");
        let shown = c.shown.clone().expect("the plan card");
        assert_eq!(shown.question, "Approve this plan?");
        assert_eq!(shown.choices.first().map(String::as_str), Some("Yes"));
        let pane = app.tabs.get(tab).unwrap().pane.as_ref().unwrap();
        let p = super::super::card_call(&pane.chat.question, &pane.model).expect("the call from the request");
        let Kind::Tool(kind) = p.kind else { panic!() };
        assert_eq!(super::super::detail(kind).0, ["1. Parse", "2. Print"], "the plan is on the card");
        let hits = foot(&mut app, tab);
        assert!(!hits.contains(&Hit::Open), "{hits:?}");
        assert!(press_on(&mut app, tab, Hit::Option(0)));
        let (id, _) = allowed(&fake).expect("approved");
        assert_eq!(id, "p1");
        // Keep planning: the last choice declines, and never interrupts the turn.
        feed(&mut app, tab, &fake, &plan.replace("p1", "p2"));
        let last = card(&app, tab).shown.as_ref().unwrap().choices.len() - 1;
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Option(last)));
        let sent = fake.take_sent();
        assert!(
            sent.iter().any(|o| matches!(o, Outgoing::Answer { request_id, answer: Answer::Deny { interrupt: false, .. } } if request_id == "p2")),
            "{sent:?}"
        );
    }

    #[test]
    fn esc_on_a_request_card_declines_that_request_only_and_never_interrupts_the_turn() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"q5","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Go?","header":"Go","options":[{"label":"Yes","description":""},{"label":"No","description":""}],"multiSelect":false}]},"tool_use_id":"toolu_5"}}"#;
        feed(&mut app, tab, &fake, ask);
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Escape));
        let sent = fake.take_sent();
        assert!(
            sent.iter().any(|o| matches!(o, Outgoing::Answer { request_id, answer: Answer::Deny { interrupt: false, .. } } if request_id == "q5")),
            "{sent:?}"
        );
        assert!(!sent.iter().any(|o| matches!(o, Outgoing::Request { .. })), "no interrupt request: {sent:?}");
    }

    #[test]
    fn a_subagent_permission_request_is_a_yes_no_card_naming_it_and_answered_by_its_id() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"sa1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"cargo test"},"agent_id":"agent7","tool_use_id":"toolu_sub"}}"#;
        feed(&mut app, tab, &fake, ask);
        let prompt = card(&app, tab).prompt.clone().expect("the subagent's card");
        assert_eq!(prompt.subagent.as_deref(), Some("agent7"));
        assert!(prompt.rows.iter().any(|r| r == "$ cargo test"), "{:?}", prompt.rows);
        assert_eq!(prompt.choices.first().map(String::as_str), Some("Yes"));
        assert_eq!(prompt.choices.last().map(String::as_str), Some("No"));
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Option(0)));
        assert_eq!(allowed(&fake).map(|a| a.0).as_deref(), Some("sa1"));
        // Its No declines that request only.
        feed(&mut app, tab, &fake, &ask.replace("sa1", "sa2"));
        paint(&mut app, tab);
        let no = card(&app, tab).prompt.as_ref().unwrap().choices.len() - 1;
        assert!(press_on(&mut app, tab, Hit::Option(no)));
        assert!(denied(&fake, "sa2"));
    }

    #[test]
    fn a_question_or_plan_that_cannot_be_read_is_never_allowed_bare() {
        // A question whose input is not a question (no `questions`): only No, as before.
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"q2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"what":1},"tool_use_id":"toolu_2"}}"#;
        feed(&mut app, tab, &fake, ask);
        if let Some(prompt) = card(&app, tab).prompt.clone() {
            assert_eq!(prompt.choices, ["No"], "no Yes: it would allow the question with no answers");
        }
        for hit in [Hit::Option(0), Hit::Option(1)] {
            press_on(&mut app, tab, hit);
            assert!(allowed(&fake).is_none(), "{hit:?} allows nothing");
        }
        // A subagent's question is never paired with a call of the conversation: only No.
        let (mut app, tab, fake) = self::app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let agent = r#"{"type":"control_request","request_id":"a9","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[]},"agent_id":"t1"}}"#;
        feed(&mut app, tab, &fake, agent);
        assert_eq!(card(&app, tab).prompt.as_ref().map(|p| p.choices.clone()), Some(vec!["No".to_owned()]));
        let hits = foot(&mut app, tab);
        assert!(!hits.contains(&Hit::Open), "{hits:?}");
        press_on(&mut app, tab, Hit::Option(0));
        assert!(denied(&fake, "a9"));
        // A plain permission request is still drawn with its Yes from the request alone.
        let (mut app, tab, fake) = self::app(vec![]);
        feed(&mut app, tab, &fake, READY);
        feed(&mut app, tab, &fake, &bash_ask("r0", "toolu_other"));
        assert_eq!(card(&app, tab).prompt.as_ref().map(|p| p.choices[0].clone()).as_deref(), Some("Yes"));
    }

    #[test]
    fn a_question_drawn_from_its_request_becomes_its_form_once_the_call_is_read() {
        let (mut app, tab, fake) = app(vec![q("Fruits?", false)]);
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"q1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Fruits?","header":"Fruit","options":[{"label":"Apple","description":""},{"label":"Plum","description":""}]}]},"tool_use_id":"toolu_7"}}"#;
        fake.push(ask);
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        fake.take_sent();
        assert_eq!(card(&app, tab).answerable, Some(super::super::REQUEST_ITEM.offset), "from the request meanwhile");
        assert!(card(&app, tab).prompt.is_none());
        // The transcript shows the call: the form, answered with what was picked.
        let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
        let item = pane.model.items.get_mut(&ItemId { offset: AT, block: 0 }).unwrap();
        if let ItemKind::Tool { id, .. } = &mut item.kind {
            *id = "toolu_7".into();
        }
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        assert!(card(&app, tab).answerable.is_some() && card(&app, tab).prompt.is_none());
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Option(1)));
        let (id, input) = allowed(&fake).expect("the answer");
        assert_eq!((id.as_str(), &input["answers"]), ("q1", &serde_json::json!({"Fruits?": "Plum"})));
    }

    /// A stream tab whose turn runs `sleep 30` in the foreground, with a background shell and a
    /// background agent running.
    fn background_app() -> (AppState, u64, Arc<Fake>) {
        let (mut app, tab, fake) = app(vec![]);
        let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
        let kind = ItemKind::Tool {
            id: "toolu_sleep".into(),
            name: "Bash".into(),
            summary: "sleep 30".into(),
            file_path: None,
            state: ToolState::Running,
            duration_ms: None,
            pictures: vec![],
            subagent: None,
            denial: None,
            card: Some(ToolCard::Shell { command: "sleep 30".into(), result: vec![] }),
        };
        pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
        pane.model.shells.push(claude_switch_core::transcript::BackgroundShell {
            kind: claude_switch_core::transcript::ShellKind::Command,
            tool: ItemId { offset: 50, block: 0 },
            id: "bqjycrd4q".into(),
            command: "npm run dev".into(),
            output: String::new(),
            status: claude_switch_core::transcript::ShellStatus::Running,
            start_ms: None,
            end_ms: None,
        });
        pane.model.launched.push(claude_switch_core::transcript::Launched {
            at: ItemId { offset: 60, block: 0 },
            id: "a4ed762e8b56f6e61".into(),
            kind: LaunchKind::Agent,
            open: true,
            workflow: None,
            start_ms: None,
            end: None,
        });
        pane.model.agents.push(claude_switch_core::transcript::Subagent {
            id: "a4ed762e8b56f6e61".into(),
            agent_type: Some("Explore".into()),
            description: Some("map the crate".into()),
            ..Default::default()
        });
        feed(&mut app, tab, &fake, READY);
        feed(&mut app, tab, &fake, r#"{"type":"system","subtype":"init","session_id":"s","user_message_uuids":[]}"#);
        (app, tab, fake)
    }

    fn requests(fake: &Fake) -> Vec<claude_switch_stream::wire::Request> {
        fake.take_sent()
            .into_iter()
            .filter_map(|o| match o {
                Outgoing::Request { body, .. } => Some(body),
                _ => None,
            })
            .collect()
    }

    fn card(app: &AppState, tab: u64) -> &Card {
        &app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.question
    }

    #[test]
    fn run_in_background_names_the_running_shell_call_once() {
        let (mut app, tab, fake) = background_app();
        assert_eq!(card(&app, tab).background.as_ref().map(|s| s.command.as_str()), Some("sleep 30"));
        assert!(press_on(&mut app, tab, Hit::Background));
        assert_eq!(
            requests(&fake),
            [claude_switch_stream::wire::Request::BackgroundTasks { tool_use_id: Some("toolu_sleep".into()) }]
        );
        assert!(press_on(&mut app, tab, Hit::Background));
        assert!(requests(&fake).is_empty(), "once while it is on its way");
        // The call moved: its result came, nothing pending any more.
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, r#"{"type":"system","subtype":"status","status":null}"#);
        assert!(card(&app, tab).background.is_none() && card(&app, tab).background_step.is_none());
    }

    #[test]
    fn rising_background_card_withholds_stop_until_settled() {
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::{Gfx, Painter, Rect};
        let (mut app, tab, _fake) = background_app();
        let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
        pane.model.loaded = true;
        pane.ui.set_chat(true);
        let agents = std::mem::take(&mut pane.chat.question.agents);
        let now = Instant::now();
        let area = Rect::new(0., 0., 900., 680.);
        let mut bmp = Bitmap::new(900, 680);
        let mut gfx = Gfx::new();
        let mut stop = |app: &mut AppState, ms| {
            app.hits.clear();
            app.layout_chat(area);
            app.draw_chat_with(
                &mut Painter::new(&mut bmp, &mut gfx, 1.),
                area,
                &mdshared_ui::theme::DARK,
                now + std::time::Duration::from_millis(ms),
                true,
                true,
            );
            app.hits.iter().any(|(_, hit)| {
                matches!(hit, crate::view::Target::Chat(crate::view::chat::Control::Question(Hit::StopAgent(_))))
            })
        };
        assert!(!stop(&mut app, 0));
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question.agents = agents;
        assert!(!stop(&mut app, 10));
        assert!(!stop(&mut app, 80));
        assert!(stop(&mut app, 160));
    }

    #[test]
    fn each_background_shell_and_agent_has_its_own_stop_by_task_id() {
        let (mut app, tab, fake) = background_app();
        let offers: Vec<_> = card(&app, tab).agents.iter().map(|a| (a.name.clone(), a.task.clone())).collect();
        assert_eq!(
            offers,
            [
                ("Shell".to_owned(), Some("bqjycrd4q".to_owned())),
                ("Explore".to_owned(), Some("a4ed762e8b56f6e61".to_owned()))
            ]
        );
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::StopAgent(1)));
        assert_eq!(
            requests(&fake),
            [claude_switch_stream::wire::Request::StopTask { task_id: "a4ed762e8b56f6e61".into() }],
            "only that task"
        );
        assert!(card(&app, tab).agents[1].stopping && !card(&app, tab).agents[0].stopping);
        assert!(press_on(&mut app, tab, Hit::StopAgent(1)));
        assert!(requests(&fake).is_empty(), "not asked twice");
        // Claude Code refuses: the stop is offered again, with the reason. (`cs-2` was the
        // settings request written at start.)
        feed(
            &mut app,
            tab,
            &fake,
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"cs-3","error":"no such task"}}"#,
        );
        assert!(!card(&app, tab).agents[1].stopping);
        assert_eq!(card(&app, tab).error, Some(NOT_STOPPED));
    }

    /// What the painter notes of the card as it draws it.
    fn paint(app: &mut AppState, tab: u64) {
        let card = &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question;
        card.painted_revision = Some((card.revision, 0));
        card.painted_tasks = card.agents.iter().map(|a| a.task.clone()).collect();
    }

    #[test]
    fn a_stop_names_the_task_its_row_was_painted_for_never_the_one_that_moved_up() {
        let (mut app, tab, fake) = background_app();
        paint(&mut app, tab);
        // The shell ends before the click lands: the agent moves up into its row.
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.shells.clear();
        feed(&mut app, tab, &fake, r#"{"type":"system","subtype":"status","status":null}"#);
        assert_eq!(card(&app, tab).agents.len(), 1);
        assert!(press_on(&mut app, tab, Hit::StopAgent(0)));
        assert!(requests(&fake).is_empty(), "the row was painted for the shell, which is gone");
        // Painted again: the row is the agent's.
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::StopAgent(0)));
        assert_eq!(
            requests(&fake),
            [claude_switch_stream::wire::Request::StopTask { task_id: "a4ed762e8b56f6e61".into() }]
        );
    }

    /// The conversation's pending call: a Bash `mkdir x` with this tool use id.
    fn bash_call(app: &mut AppState, tab: u64, tool_use_id: &str) {
        let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
        let kind = ItemKind::Tool {
            id: tool_use_id.into(),
            name: "Bash".into(),
            summary: "mkdir x".into(),
            file_path: None,
            state: ToolState::Running,
            duration_ms: None,
            pictures: vec![],
            subagent: None,
            denial: None,
            card: Some(ToolCard::Shell { command: "mkdir x".into(), result: vec![] }),
        };
        pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
    }

    fn bash_ask(request_id: &str, tool_use_id: &str) -> String {
        format!(
            r#"{{"type":"control_request","request_id":"{request_id}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"mkdir x"}},"tool_use_id":"{tool_use_id}"}}}}"#
        )
    }

    #[test]
    fn a_permission_card_is_its_own_calls_and_a_click_for_one_request_never_allows_the_next() {
        let (mut app, tab, fake) = app(vec![]);
        bash_call(&mut app, tab, "toolu_a");
        feed(&mut app, tab, &fake, READY);
        // A request for another call than the one the transcript shows is not drawn on it.
        feed(&mut app, tab, &fake, &bash_ask("r0", "toolu_other"));
        assert!(card(&app, tab).answerable.is_none(), "not paired with a call that is not its own");
        assert!(card(&app, tab).prompt.is_some(), "drawn from the request alone meanwhile");
        feed(&mut app, tab, &fake, r#"{"type":"control_cancel_request","request_id":"r0"}"#);
        feed(&mut app, tab, &fake, &bash_ask("r1", "toolu_a"));
        assert!(card(&app, tab).answerable.is_some());
        paint(&mut app, tab);
        // Before the next frame, r1 is withdrawn and an identical call's request takes its place.
        bash_call(&mut app, tab, "toolu_b");
        fake.push(r#"{"type":"control_cancel_request","request_id":"r1"}"#);
        fake.push(&bash_ask("r2", "toolu_b"));
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        fake.take_sent();
        assert!(card(&app, tab).answerable.is_some(), "the same card, for r2");
        assert!(press_on(&mut app, tab, Hit::Option(0)));
        assert!(allowed(&fake).is_none(), "the click was painted for r1: r2 is not allowed by it");
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Option(0)));
        assert_eq!(allowed(&fake).map(|a| a.0).as_deref(), Some("r2"));
    }

    #[test]
    fn nothing_goes_to_the_background_while_claude_code_asks() {
        let (mut app, tab, fake) = background_app();
        let ask = r#"{"type":"control_request","request_id":"p1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"x"}}}"#;
        feed(&mut app, tab, &fake, ask);
        assert!(card(&app, tab).background.is_none(), "the call waits for the answer, it does not run");
    }

    #[test]
    fn a_stream_permission_card_cools_down_and_requires_focus_before_enter() {
        use mdshared_ui::keys::{KeyName, Mods};
        let (mut app, tab, fake) = app(vec![]);
        bash_call(&mut app, tab, "toolu_a");
        feed(&mut app, tab, &fake, READY);
        feed(&mut app, tab, &fake, &bash_ask("r_cool", "toolu_a"));
        let now = Instant::now();
        {
            let c = &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question;
            c.painted_gen = Some(c.card_gen);
            c.armed_at = Some(now + super::super::ARM_DELAY);
        }
        // Click and Enter during the 500 ms cooldown are ignored.
        let soon = now + std::time::Duration::from_millis(200);
        assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), soon, Hit::Option(0)));
        assert!(allowed(&fake).is_none());
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), soon, &KeyName::Enter, Mods::default(), None));
        assert!(allowed(&fake).is_none());
        // Once armed, Enter still does not approve until Tab or arrows focus a choice.
        let armed = now + super::super::ARM_DELAY;
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed, &KeyName::Enter, Mods::default(), None));
        assert!(allowed(&fake).is_none());
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed, &KeyName::Tab, Mods::default(), None));
        assert_eq!(card(&app, tab).focus_target, Some(Hit::Option(0)));
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed, &KeyName::Enter, Mods::default(), None));
        assert_eq!(allowed(&fake).map(|a| a.0).as_deref(), Some("r_cool"));
    }

    /// Finding #1: replacing subagent A (Yes / No) with subagent B (Yes / Always allow / No) at
    /// the exact same window width and scale rebuilds the prompt layout cache so lines, badge and
    /// choice labels always match B and clicking No never grants B's Always allow suggestion.
    #[test]
    fn a_second_subagent_request_at_the_same_width_never_reuses_the_previous_requests_command_or_button_labels() {
        let (mut app, tab, fake) = app(vec![]);
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            pane.model.chat.pending = None;
            pane.model.agents.push(claude_switch_core::transcript::Subagent {
                id: "ag_a".into(),
                agent_type: Some("Explore".into()),
                ..Default::default()
            });
            pane.model.agents.push(claude_switch_core::transcript::Subagent {
                id: "ag_b".into(),
                agent_type: Some("Worker".into()),
                ..Default::default()
            });
        }
        feed(&mut app, tab, &fake, READY);
        let ask_a = r#"{"type":"control_request","request_id":"req_a","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo alpha"},"agent_id":"ag_a"}}"#;
        feed(&mut app, tab, &fake, ask_a);
        let t0 = Instant::now();
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            pane.chat.layout.box_frame = mdshared_ui::gfx::Rect::new(0.0, 400.0, 752.0, 80.0);
            super::super::place(&mut pane.chat, &pane.model);
            pane.chat.question.prompt_painted(t0);
        }
        let choices_a: Vec<String> = card(&app, tab).prompt.as_ref().unwrap().choices.clone();
        assert_eq!(choices_a, ["Yes", "No"]);

        // Subagent B replaces A at the exact same width (752.0) and scale (1.0), with 3 choices.
        feed(&mut app, tab, &fake, r#"{"type":"control_cancel_request","request_id":"req_a"}"#);
        let ask_b = r#"{"type":"control_request","request_id":"req_b","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo beta"},"agent_id":"ag_b","permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}"#;
        feed(&mut app, tab, &fake, ask_b);
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            pane.chat.layout.box_frame = mdshared_ui::gfx::Rect::new(0.0, 400.0, 752.0, 80.0);
            super::super::place(&mut pane.chat, &pane.model);
        }
        let c = card(&app, tab);
        let p = c.prompt.as_ref().unwrap();
        assert_eq!(p.subagent.as_deref(), Some("Worker"));
        assert_eq!(p.choices, ["Yes", "Yes, and allow edits for this session", "No"]);
        let view_labels: Vec<String> = c.prompt_view_choice_labels();
        assert_eq!(view_labels, ["Yes", "Yes, and allow edits for this session", "No"], "choice labels match B");
        let view_text = c.prompt_view_text();
        assert!(
            view_text.contains("echo beta") && !view_text.contains("echo alpha"),
            "prompt text matches B: {view_text}"
        );
        paint(&mut app, tab);
        // Clicking the 3rd button (index 2, "No") denies B rather than granting.
        assert!(press_on(&mut app, tab, Hit::Option(2)));
        assert!(denied(&fake, "req_b"));
        assert!(allowed(&fake).is_none());

        // Even if `prompt_view` is reused directly without being reset, changing `prompt` or
        // `stream_request` at identical `(width, scale, revision)` invalidates the layout cache.
        let mut reuse = Card::default();
        let p_a = super::super::prompt::Prompt {
            rows: vec!["Bash".into(), "$ echo one".into()],
            question: "Do you want to proceed?".into(),
            choices: vec!["Yes".into(), "No".into()],
            whole: true,
            subagent: Some("Explore".into()),
        };
        let p_b = super::super::prompt::Prompt {
            rows: vec!["Bash".into(), "$ echo two".into()],
            question: "Do you want to proceed?".into(),
            choices: vec!["Yes".into(), "Yes, always".into(), "No".into()],
            whole: true,
            subagent: Some("Worker".into()),
        };
        reuse.prompt = Some(p_a);
        reuse.stream_request = Some("r1".into());
        let _ = super::super::prompt::height(&mut reuse, 752.0);
        assert_eq!(reuse.prompt_view_choice_labels(), ["Yes", "No"]);
        reuse.prompt = Some(p_b);
        reuse.stream_request = Some("r2".into());
        let _ = super::super::prompt::height(&mut reuse, 752.0);
        assert_eq!(reuse.prompt_view_choice_labels(), ["Yes", "Yes, always", "No"]);
        assert!(reuse.prompt_view_text().contains("echo two") && !reuse.prompt_view_text().contains("echo one"));
    }

    /// Finding #6: when the transcript catches up and replaces the request-built fallback call for
    /// the same stream `AskUserQuestion`, picked options (matched by label) and Other text survive.
    #[test]
    fn stream_form_answers_survive_when_the_transcript_call_replaces_the_request_fallback() {
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"f_swap","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Fruits?","header":"Fruit","options":[{"label":"Apple","description":""},{"label":"Plum","description":""}],"multiSelect":true},{"question":"Why?","header":"Why","options":[{"label":"Taste","description":""},{"label":"Price","description":""}],"multiSelect":false}]},"tool_use_id":"toolu_swap"}}"#;
        feed(&mut app, tab, &fake, ask);
        assert_eq!(card(&app, tab).answerable, Some(super::super::REQUEST_ITEM.offset));

        // User picks "Plum" on Q0 and types "Freshness" in Q1's Other field before transcript arrives.
        assert!(press_on(&mut app, tab, Hit::FormOption(0, 1)));
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question.form.fields[1].set_text("Freshness");

        // Now the transcript arrives with the matching tool_use_id (even with Q0 options reordered).
        let option =
            |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
        let transcript_qs = vec![
            Question {
                header: "Fruit".into(),
                question: "Fruits?".into(),
                options: vec![option("Plum"), option("Apple")],
                multi_select: true,
            },
            Question {
                header: "Why".into(),
                question: "Why?".into(),
                options: vec![option("Taste"), option("Price")],
                multi_select: false,
            },
        ];
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            let kind = ItemKind::Tool {
                id: "toolu_swap".into(),
                name: QUESTION_TOOL.into(),
                summary: QUESTION_TOOL.into(),
                file_path: None,
                state: ToolState::Running,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                denial: None,
                card: Some(ToolCard::Questions(transcript_qs)),
            };
            pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
            pane.model.chat.pending = Some(AT);
        }
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        assert_eq!(card(&app, tab).answerable, Some(AT), "swapped to transcript call");
        assert_eq!(card(&app, tab).form.chosen[0], [true, false], "Plum matched by label at its new index");
        assert_eq!(card(&app, tab).form.fields[1].text(), "Freshness", "Other text kept across source swap");
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Submit));
        let (id, input) = allowed(&fake).expect("submitted preserved answers");
        assert_eq!(id, "f_swap");
        assert_eq!(input["answers"], serde_json::json!({"Fruits?": "Plum", "Why?": "Freshness"}));
    }

    /// Follow-up #1 (P1): remapping across a source swap requires exact, unique question text and
    /// option labels (no space-squashing); missing exact matches or ambiguous duplicates clear
    /// that answer instead of substituting another option.
    #[test]
    fn stream_form_remapping_requires_exact_unique_labels_and_clears_ambiguous_or_space_only_matches() {
        let option =
            |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"f_exact","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Pick?","header":"Pick","options":[{"label":"A B","description":""},{"label":"AB","description":""},{"label":"C","description":""}],"multiSelect":false},{"question":"Why?","header":"Why","options":[{"label":"Fast","description":""},{"label":"Safe","description":""}],"multiSelect":false}]},"tool_use_id":"toolu_exact"}}"#;
        feed(&mut app, tab, &fake, ask);
        // Select "AB" (index 1) on Q0 and "Fast" (index 0) on Q1.
        assert!(press_on(&mut app, tab, Hit::FormOption(0, 1)));
        assert!(press_on(&mut app, tab, Hit::FormOption(1, 0)));

        // Transcript arrives with Q0 reordered to ["A B", "C", "AB"]: must match exact "AB" at 2,
        // never "A B" at 0.
        let reordered = vec![
            Question {
                header: "Pick".into(),
                question: "Pick?".into(),
                options: vec![option("A B"), option("C"), option("AB")],
                multi_select: false,
            },
            Question {
                header: "Why".into(),
                question: "Why?".into(),
                options: vec![option("Fast"), option("Safe")],
                multi_select: false,
            },
        ];
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            let kind = ItemKind::Tool {
                id: "toolu_exact".into(),
                name: QUESTION_TOOL.into(),
                summary: QUESTION_TOOL.into(),
                file_path: None,
                state: ToolState::Running,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                denial: None,
                card: Some(ToolCard::Questions(reordered)),
            };
            pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
            pane.model.chat.pending = Some(AT);
        }
        let _ = crate::view::chat::stream::drain(
            app.tabs.get_mut(tab).unwrap(),
            Instant::now(),
            true,
            true,
            &app.cc_update,
            false,
        );
        assert_eq!(card(&app, tab).form.chosen[0], [false, false, true], "exact match keeps AB, never A B");
        paint(&mut app, tab);
        assert!(press_on(&mut app, tab, Hit::Submit));
        let (id, input) = allowed(&fake).expect("exact answer sent");
        assert_eq!(id, "f_exact");
        assert_eq!(input["answers"], serde_json::json!({"Pick?": "AB", "Why?": "Fast"}));

        // Direct Picks::fit edge cases: space-only mismatch, duplicate option labels, and duplicate
        // question texts must clear the answer rather than guess.
        let mut picks = super::super::Picks::default();
        let initial = vec![Question {
            header: "Pick".into(),
            question: "Pick?".into(),
            options: vec![option("A B"), option("AB"), option("C")],
            multi_select: false,
        }];
        picks.fit(&initial);
        picks.chosen[0][1] = true; // "AB"
        // Space-only match ("A B" only, no exact "AB"): cleared.
        let space_only = vec![Question {
            header: "Pick".into(),
            question: "Pick?".into(),
            options: vec![option("A B"), option("C")],
            multi_select: false,
        }];
        assert_eq!(picks.fit(&space_only), Some(0));
        assert_eq!(picks.chosen[0], [false, false], "must not squash spaces to match A B");
        assert!(picks.missing[0] && picks.needs_review[0], "single-select drop marks question for review");

        // Ambiguous duplicate option label in new options: cleared and marked for review.
        picks.fit(&initial);
        picks.chosen[0][1] = true;
        let dup_opts = vec![Question {
            header: "Pick".into(),
            question: "Pick?".into(),
            options: vec![option("A B"), option("AB"), option("AB")],
            multi_select: false,
        }];
        assert_eq!(picks.fit(&dup_opts), Some(0));
        assert_eq!(picks.chosen[0], [false, false, false], "ambiguous duplicate option clears selection");
        assert!(picks.missing[0] && picks.needs_review[0]);

        // Ambiguous duplicate question text: cleared and marked for review.
        picks.fit(&initial);
        picks.chosen[0][1] = true;
        picks.fields[0].set_text("note");
        let dup_qs = vec![initial[0].clone(), initial[0].clone()];
        assert_eq!(picks.fit(&dup_qs), Some(0));
        assert_eq!(picks.chosen[0], [false, false, false]);
        assert_eq!(picks.chosen[1], [false, false, false]);
        assert_eq!(picks.fields[0].text(), "");
        assert_eq!(picks.missing, [true, true]);
        assert_eq!(picks.needs_review, [true, true]);
    }

    /// Paints the stream tab's card in a `w x h` window at `now` and returns its painted `Hit`s.
    fn paint_stream_card(app: &mut AppState, tab: u64, w: f32, h: f32, now: Instant) -> Vec<Hit> {
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::{Gfx, Painter, Rect};
        app.layout_chat(Rect::new(0.0, 0.0, w, h));
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(w as u32, h as u32);
        let mut hits = Vec::new();
        {
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            let pal = mdshared_ui::theme::DARK;
            p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            super::super::Draw {
                pal: &pal,
                scheme: mdshared_ui::termview::Scheme::from_palette(&pal),
                hover: None,
                focused: true,
                now,
            }
            .card(&mut p, &mut pane.chat, &pane.model, &mut hits);
        }
        hits.into_iter()
            .filter_map(|(_, target)| match target {
                crate::view::Target::Chat(crate::view::chat::Control::Question(hit)) => Some(hit),
                _ => None,
            })
            .collect()
    }

    /// Follow-up #2 (P2): long stream subagent prompts advance via `Hit::More` on both click and
    /// keyboard Tab+Enter until every row has been shown, then unlock approval.
    #[test]
    fn a_long_stream_subagent_prompt_advances_on_more_click_and_enter_before_approving() {
        use mdshared_ui::keys::{KeyName, Mods};
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let long_cmd = (1..=24).map(|i| format!("echo step {i}")).collect::<Vec<_>>().join("\\n");
        let ask1 = format!(
            r#"{{"type":"control_request","request_id":"sa_long_1","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{long_cmd}"}},"agent_id":"worker1"}}}}"#
        );
        feed(&mut app, tab, &fake, &ask1);
        let t0 = Instant::now();
        let (w, h) = (752.0, 430.0);
        let hits = paint_stream_card(&mut app, tab, w, h, t0);
        assert!(hits.contains(&Hit::More), "short window offers More: {hits:?}");
        assert!(!hits.contains(&Hit::Option(0)), "choices stay disabled until scrolled to the end");
        // Premature Option(0) sends nothing while painted unread.
        let armed = t0 + super::super::ARM_DELAY;
        assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), armed, Hit::Option(0)));
        assert!(allowed(&fake).is_none());

        // Path A: clicking Hit::More advances page by page until choices unlock.
        let mut clicks = 0;
        while paint_stream_card(&mut app, tab, w, h, armed).contains(&Hit::More) {
            assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), armed, Hit::More));
            clicks += 1;
            assert!(clicks < 20, "More must reach the end");
        }
        assert!(clicks > 0);
        let final_hits = paint_stream_card(&mut app, tab, w, h, armed);
        assert!(final_hits.contains(&Hit::Option(0)), "choices unlock after reaching the end");
        assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), armed, Hit::Option(0)));
        assert_eq!(allowed(&fake).map(|a| a.0).as_deref(), Some("sa_long_1"));

        // Path B: keyboard Tab + Enter on Hit::More advances to the end, then Tab + Enter approves.
        let ask2 = ask1.replace("sa_long_1", "sa_long_2");
        feed(&mut app, tab, &fake, &ask2);
        let t1 = armed + std::time::Duration::from_secs(1);
        let hits = paint_stream_card(&mut app, tab, w, h, t1);
        assert!(hits.contains(&Hit::More));
        let armed2 = t1 + super::super::ARM_DELAY;
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed2, &KeyName::Tab, Mods::default(), None));
        assert_eq!(card(&app, tab).focus_target, Some(Hit::More));
        let mut presses = 0;
        while paint_stream_card(&mut app, tab, w, h, armed2).contains(&Hit::More) {
            assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed2, &KeyName::Enter, Mods::default(), None));
            presses += 1;
            assert!(presses < 20, "Enter on More must reach the end");
        }
        assert!(presses > 0);
        assert_eq!(card(&app, tab).focus_target, None, "stale More focus clears once the end is reached");
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed2, &KeyName::Tab, Mods::default(), None));
        assert_eq!(card(&app, tab).focus_target, Some(Hit::Option(0)));
        assert!(super::super::key(app.tabs.get_mut(tab).unwrap(), armed2, &KeyName::Enter, Mods::default(), None));
        assert_eq!(allowed(&fake).map(|a| a.0).as_deref(), Some("sa_long_2"));
    }

    /// Recheck #2 (P1): when a source swap drops any selection of a question (e.g. multi-select
    /// `Build` + `Test` where `Build` becomes duplicated), the entire answer for that question is
    /// cleared (never keeping a partial multi-select), marked missing/needing review, and Submit
    /// refuses while scrolling the question back into view with a notice.
    #[test]
    fn dropping_any_selection_on_source_swap_clears_that_question_marks_missing_refuses_submit_and_scrolls_it_into_view()
     {
        let option =
            |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
        let (mut app, tab, fake) = app(vec![]);
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().model.chat.pending = None;
        feed(&mut app, tab, &fake, READY);
        let ask = r#"{"type":"control_request","request_id":"f_partial","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Steps?","header":"Steps","options":[{"label":"Build","description":""},{"label":"Test","description":""},{"label":"Lint","description":""}],"multiSelect":true},{"question":"Mode?","header":"Mode","options":[{"label":"Fast","description":""},{"label":"Safe","description":""}],"multiSelect":false},{"question":"Target?","header":"Target","options":[{"label":"Debug","description":""},{"label":"Release","description":""}],"multiSelect":false}]},"tool_use_id":"toolu_partial"}}"#;
        feed(&mut app, tab, &fake, ask);

        // Pick Build + Test (plus Other text) on Q0, Fast on Q1, Debug on Q2.
        assert!(press_on(&mut app, tab, Hit::FormOption(0, 0)));
        assert!(press_on(&mut app, tab, Hit::FormOption(0, 1)));
        app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.question.form.fields[0].set_text("extra");
        assert!(press_on(&mut app, tab, Hit::FormOption(1, 0)));
        assert!(press_on(&mut app, tab, Hit::FormOption(2, 0)));

        // Paint in a short window and scroll down so Q0 is offscreen above the viewport.
        let t0 = Instant::now();
        let (w, h) = (752.0, 420.0);
        paint_stream_card(&mut app, tab, w, h, t0);
        let armed = t0 + super::super::ARM_DELAY;
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            let over = (pane.chat.question.natural - pane.chat.question.rect.h).max(0.0).floor();
            assert!(over > 40.0, "form must scroll in short window (over={over})");
            pane.chat.question.scroll = over;
        }
        paint_stream_card(&mut app, tab, w, h, armed);
        assert!(card(&app, tab).scroll > card(&app, tab).form.spans[0].0, "Q0 is scrolled offscreen");

        // Matching transcript arrives with Q0 options ["Test", "Build", "Build"]: Build is now
        // ambiguous while Test still has a unique exact match.
        let transcript_qs = vec![
            Question {
                header: "Steps".into(),
                question: "Steps?".into(),
                options: vec![option("Test"), option("Build"), option("Build")],
                multi_select: true,
            },
            Question {
                header: "Mode".into(),
                question: "Mode?".into(),
                options: vec![option("Fast"), option("Safe")],
                multi_select: false,
            },
            Question {
                header: "Target".into(),
                question: "Target?".into(),
                options: vec![option("Debug"), option("Release")],
                multi_select: false,
            },
        ];
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            let kind = ItemKind::Tool {
                id: "toolu_partial".into(),
                name: QUESTION_TOOL.into(),
                summary: QUESTION_TOOL.into(),
                file_path: None,
                state: ToolState::Running,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                denial: None,
                card: Some(ToolCard::Questions(transcript_qs)),
            };
            pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
            pane.model.chat.pending = Some(AT);
        }
        let _ =
            crate::view::chat::stream::drain(app.tabs.get_mut(tab).unwrap(), armed, true, true, &app.cc_update, false);
        // The entire answer for Q0 must be cleared (no partial "Test" or lone "extra"), marked
        // missing/needing review, with Q1 and Q2 untouched.
        let c = card(&app, tab);
        assert_eq!(c.form.chosen[0], [false, false, false], "no partial multi-select kept");
        assert_eq!(c.form.fields[0].text(), "", "Other text for the affected question is cleared too");
        assert_eq!(c.form.chosen[1], [true, false], "unaffected Q1 answer kept");
        assert_eq!(c.form.chosen[2], [true, false], "unaffected Q2 answer kept");
        assert_eq!(c.form.missing, [true, false, false]);
        assert_eq!(c.form.needs_review, [true, false, false]);
        assert_eq!(c.error, Some(super::super::RECHECK_ANSWER));

        // Even if Q0 is scrolled offscreen again when Submit answers is clicked, Submit refuses,
        // keeps the notice, and scrolls Q0 back into view.
        paint_stream_card(&mut app, tab, w, h, armed);
        {
            let pane = app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap();
            let over = (pane.chat.question.natural - pane.chat.question.rect.h).max(0.0).floor();
            pane.chat.question.scroll = over;
        }
        paint_stream_card(&mut app, tab, w, h, armed);
        let scrolled_away = card(&app, tab).scroll;
        assert!(scrolled_away > 0.0);
        assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), armed, Hit::Submit));
        assert!(allowed(&fake).is_none(), "Submit must never send a partial multi-select answer");
        let c = card(&app, tab);
        assert_eq!(c.error, Some(super::super::RECHECK_ANSWER));
        assert!(c.form.missing[0]);
        assert!(c.scroll < scrolled_away, "Submit scrolled Q0 back into view ({} < {})", c.scroll, scrolled_away);

        // Once the user explicitly re-answers Q0, Submit succeeds with their fresh choice.
        assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), armed, Hit::FormOption(0, 0)));
        assert!(!card(&app, tab).form.needs_review[0] && !card(&app, tab).form.missing[0]);
        assert!(super::super::press(app.tabs.get_mut(tab).unwrap(), armed, Hit::Submit));
        let (id, input) = allowed(&fake).expect("Submit succeeds after re-answering Q0");
        assert_eq!(id, "f_partial");
        assert_eq!(input["answers"], serde_json::json!({"Steps?": "Test", "Mode?": "Fast", "Target?": "Debug"}));
    }
}
