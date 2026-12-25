//! Claude's questions and permission prompts, answered from Chat. What is asked comes from the
//! transcript (the `AskUserQuestion` input, or the pending tool call); a permission prompt's choices
//! come from the screen's own menu. A key is written only while the terminal shows that same prompt
//! for that same call. The highlight is moved with the arrow keys and Enter is written only after
//! the screen shows it on the chosen row; a typed answer or comment must be visible before Enter.
//! Nothing is pre-selected and nothing is answered without a click. Anything unexpected fails
//! closed, says why and opens the drawer. Screen patterns live in `screens`.
//!
//! A form (several questions, or a multi-select one) is picked in the card first; Submit then
//! drives the CLI's form one key at a time, each written only once the screen shows what the key
//! before should have led to (the highlight moved, the box ticked, the text typed, the next
//! question or the review opened), and "Submit answers" only once the review reads every answer
//! as picked.
pub(super) mod agent_send;
mod background;
mod blocked;
mod cards;
pub(in crate::view) mod denials;
mod preview;
mod prompt;
pub(in crate::view) mod rewind;
pub(super) mod run_anyway;
pub(super) mod screens;
pub(super) mod stream_card;

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{ItemId, ItemKind, Question, ToolCard, ToolState};
use mdshared_term::Screen;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textfield::{FieldColors, FieldHit, TextField};
use mdshared_ui::theme::Palette;

use super::{Chat, Control, Drawer};
use crate::state::Target;
use crate::tabs::Tab;
use crate::view::model::Model;
use screens::collapse;

const STEP: Duration = Duration::from_secs(2);
const RESULT: Duration = Duration::from_secs(8);
const SENDING_DELAY: Duration = Duration::from_millis(300);
const MAX_TEXT: usize = 2000;

const NOT_SHOWN: &str = "The terminal is not showing this question, so nothing was sent. Answer it in the terminal.";
const NOT_SHOWN_TOOL: &str =
    "The terminal is not showing this request for this tool call, so nothing was sent. Answer it in the terminal.";
const NOT_MOVED: &str = "The terminal did not move to that choice, so nothing was chosen. Check the terminal.";
const CHANGED: &str = "The prompt changed in the terminal. Check the terminal.";
/// A card's Esc refused because a row reads like the blocked list's footer offering Esc to apply
/// its marks: the list may be open behind the card, or Claude's answer may quote that footer.
const ESC_MARKS: &str = "Chat did not press Esc: a line offering \"Esc to approve\" (or retry) blocked calls \
    is on screen, from Claude Code's list of blocked calls or quoted in the conversation. Press Esc in the \
    terminal if that is what you mean.";
/// A generic card's key refused because a row reads like the blocked list's footer.
const FOOTER_KEYS: &str = "Chat did not press the key: a line like the blocked-calls list's footer is on \
    screen, perhaps quoted in a reply, and a key there could mark a call. Use the terminal.";
const NOT_TYPED: &str = "The text did not appear in the terminal's prompt; Enter was not pressed. Check the terminal.";
const NO_COMMENT: &str = "The terminal did not open its comment field; nothing was typed. Check the terminal.";
const NOT_CLOSED: &str = "The answer was sent, but the prompt is still open. Check the terminal.";
const TERMINAL_ONLY: &str = "Answer this in the terminal.";
const NO_FIELD: &str = "The terminal's prompt has no such choice. Answer it in the terminal.";
const BAD_TEXT: &str = "Type a short answer without control characters.";
const SENDING: &str = "A message is on its way to the terminal. Answer once it has gone, or Cancel it.";
const QUEUED_TEXT: &str = "A message is queued, and this text would go to the composer. Cancel the queued message first, or answer without text.";
const HELD: &str = "Your text for Claude goes to the message box once it is empty.";
const DIGIT_FIRST: &str = "Start with a word. A digit selects an option.";
const QUEUE_LIMIT: usize = 16;
const QUEUE_WAIT: Duration = Duration::from_secs(5);
const QUEUE_STOPPED: &str = "Some clicks could not be sent. Check your selections.";
const BLOCKED: &str = "Chat cannot answer now. Check the terminal.";
/// Card keys in flight stop when the terminal gets other input, Cancel is pressed or Chat is left.
pub(super) const INTERRUPTED: &str =
    "Chat stopped sending keys: the terminal got other input, or Chat was left or cancelled. Check the terminal.";
pub(super) const WAITING: &str = "Sending your answer to the terminal…";
const ASKING: &str = "Waiting for your answer";
/// Said once a key went nowhere while a card stands in the composer's place.
const TYPED_AWAY: &str = "Typing goes to the card's field once you click it. Your draft waits in the message box.";
/// How long a newly appeared card ignores clicks and keys so accidental input never approves it.
pub(super) const ARM_DELAY: Duration = Duration::from_millis(500);
pub(super) const COOLING_NOTICE: &str = "Just appeared — wait a moment.";
pub(super) const ENTER_GUARD_NOTICE: &str = "Use Tab or arrow keys to choose an action.";
const APPROVING: &str = "Waiting for your approval";
const ESC: &[u8] = b"\x1b";
const NO_ESC: &str = "This menu does not offer Esc. Use the terminal.";
const NOT_TICKED: &str = "The terminal did not tick or clear that box, so nothing more was sent. Check the terminal.";
const NO_NEXT: &str = "The terminal did not show the next question, so nothing more was sent. Check the terminal.";
const NO_REVIEW: &str =
    "The terminal did not show the review of your answers, so they were not submitted. Check the terminal.";
const REVIEW_DIFFERS: &str =
    "The terminal's review does not match your answers, so they were not submitted. Check the terminal.";
const OTHER_TAKEN: &str =
    "The terminal's \"Type something\" row already holds other text, so nothing more was sent. Check the terminal.";
const UNANSWERED: &str = "Answer this question first: pick a choice or type an answer.";
const RECHECK_ANSWER: &str = "Options changed. Review and answer this question before submitting.";
const BOTH: &str = "Pick one choice or type an answer for this question, not both.";
/// How many rows above its entries a form question's tab row and text may use.
const FORM_ROWS: usize = 20;

/// What the pending tool call asks for.
#[derive(Clone, Copy)]
pub(super) enum Kind<'a> {
    /// `AskUserQuestion`; `None` when its input could not be read.
    Question(Option<&'a [Question]>),
    /// Any other tool, which may wait for a permission prompt.
    Tool(&'a ItemKind),
}

/// The pending tool call of the main conversation.
pub(super) struct Pending<'a> {
    pub item: ItemId,
    pub kind: Kind<'a>,
    /// No other tool of the turn is pending and no subagent may be asking: a prompt on screen can
    /// only be for this one.
    pub alone: bool,
}

/// The running call of the current turn with this tool use id, as [`pending`] gives one (JSON
/// mode pairs a request with its own call, so two identical calls are two cards).
pub(super) fn running_call<'a>(model: &'a Model, tool_use_id: &str) -> Option<Pending<'a>> {
    let turn = model.chat.prompt.map_or(0, |p| p.saturating_add(1));
    let alone = pending(model).is_some_and(|p| p.alone);
    model.items.range(ItemId { offset: turn, block: 0 }..).find_map(|(id, item)| match &item.kind {
        ItemKind::Tool { id: call, name, state: ToolState::Running, card, .. } if call == tool_use_id => {
            let kind = if name == "AskUserQuestion" {
                Kind::Question(match card {
                    Some(ToolCard::Questions(questions)) => Some(questions.as_slice()),
                    _ => None,
                })
            } else {
                Kind::Tool(&item.kind)
            };
            Some(Pending { item: *id, kind, alone })
        }
        _ => None,
    })
}

/// The call the card is about: in a JSON tab the one its request was paired with by
/// `tool_use_id` (`stream_card::sync`), else the pending call.
pub(super) fn card_call<'a>(card: &'a Card, model: &'a Model) -> Option<Pending<'a>> {
    match &card.stream_call {
        Some(id) => running_call(model, id).or_else(|| request_call(card, id)),
        None => pending(model),
    }
}

/// Where a call built from a JSON tab's request alone sits: never a transcript offset.
pub(super) const REQUEST_ITEM: ItemId = ItemId { offset: u64::MAX, block: 0 };

/// A question or a plan drawn from its request alone (`stream_card::sync`), while the transcript
/// does not show the call: the same card, filled from the request's own input.
pub(super) fn request_call<'a>(card: &'a Card, tool_use_id: &str) -> Option<Pending<'a>> {
    let kind = card.stream_tool.as_ref()?;
    let ItemKind::Tool { id, name, card: tool, .. } = kind else { return None };
    if id != tool_use_id {
        return None;
    }
    let kind = if name == "AskUserQuestion" {
        Kind::Question(match tool {
            Some(ToolCard::Questions(questions)) => Some(questions.as_slice()),
            _ => None,
        })
    } else {
        Kind::Tool(kind)
    };
    Some(Pending { item: REQUEST_ITEM, kind, alone: true })
}

/// The call whose line says it waits for the card: the card's own call ([`card_call`]) when the
/// card can answer it. In a JSON tab two calls of one message share their line's offset, so the
/// newest pending call would mark the other one (review 2, 2026-12-03).
pub(super) fn awaited(card: &Card, model: &Model) -> Option<ItemId> {
    let answerable = card.answerable?;
    card_call(card, model).map(|p| p.item).filter(|item| item.offset == answerable)
}

pub(super) fn pending(model: &Model) -> Option<Pending<'_>> {
    let at = model.chat.pending.filter(|_| model.agent.is_none())?;
    let running = |item: &claude_switch_core::transcript::Item| {
        matches!(item.kind, ItemKind::Tool { state: ToolState::Running, .. })
    };
    let turn = model.chat.prompt.map_or(0, |p| p.saturating_add(1));
    let alone = model.items.range(ItemId { offset: turn, block: 0 }..).filter(|(_, item)| running(item)).count() == 1
        && !subagent_may_prompt(model);
    let range = ItemId { offset: at, block: 0 }..ItemId { offset: at.saturating_add(1), block: 0 };
    model.items.range(range).rev().find_map(|(id, item)| match &item.kind {
        ItemKind::Tool { name, state: ToolState::Running, card, .. } => {
            let kind = if name == "AskUserQuestion" {
                Kind::Question(match card {
                    Some(ToolCard::Questions(questions)) => Some(questions.as_slice()),
                    _ => None,
                })
            } else {
                Kind::Tool(&item.kind)
            };
            Some(Pending { item: *id, kind, alone })
        }
        _ => None,
    })
}

/// What the working line says while Claude waits for the user instead of working.
pub(in crate::view) fn waiting_label(model: &Model, screen: &Screen) -> Option<&'static str> {
    match pending(model)?.kind {
        Kind::Question(_) => Some(ASKING),
        Kind::Tool(kind) if is_plan(kind) => screens::plan(screen).map(|_| APPROVING),
        Kind::Tool(_) => crate::attention::screen_permission_prompt(screen).then_some(APPROVING),
    }
}

/// `label` is a working line that only says Claude waits for the user: a card that asks says it.
pub(in crate::view) fn waits_for_user(label: &str) -> bool {
    label == ASKING || label == APPROVING
}

/// One single-choice question: a click on a choice answers it.
fn simple(questions: &[Question]) -> bool {
    matches!(questions, [q] if !q.multi_select)
}

/// Several questions, or a multi-select one: the card collects every answer and one Submit
/// drives the CLI's form. Two questions worded alike could not be told apart on the screen.
fn form(questions: &[Question]) -> bool {
    !simple(questions)
        && !questions.is_empty()
        && questions
            .iter()
            .enumerate()
            .all(|(i, q)| questions[..i].iter().all(|other| squash(&other.question) != squash(&q.question)))
}

/// Chat can answer the call's questions; anything else stays in the terminal.
pub(super) fn answerable(questions: &[Question]) -> bool {
    simple(questions) || form(questions)
}

/// The text with all whitespace removed, for comparing text the screen may have wrapped.
fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// `ExitPlanMode`: the plan approval menu instead of a permission prompt.
fn is_plan(kind: &ItemKind) -> bool {
    matches!(kind, ItemKind::Tool { name, .. } if name == "ExitPlanMode")
}

/// What the screen's prompt must show for a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Needle {
    /// The whole text, as one or more whole rows of the prompt (whitespace and wrapping aside).
    Rows(String),
    /// A word of the prompt, in one of these forms: never a part of a longer word or path.
    Word(Vec<String>),
}

/// What the screen's prompt must show for this tool call: the whole command, the file's full path
/// (or its path from the session folder), the MCP server and tool, or the address. Empty when the
/// call cannot be told apart.
fn needles(kind: &ItemKind, cwd: &Path) -> Vec<Needle> {
    let ItemKind::Tool { name, summary, file_path, card, .. } = kind else { return Vec::new() };
    let needles = match (name.as_str(), card) {
        // Subagents' own prompts belong to their tools, not to the pending Agent call.
        ("Agent" | "Task", _) => Vec::new(),
        (_, Some(ToolCard::Shell { command, .. })) => vec![Needle::Rows(command.trim().to_owned())],
        _ if file_path.is_some() => {
            let path = file_path.as_deref().unwrap_or_default().trim();
            let mut forms = vec![path.to_owned()];
            if let Ok(rest) = Path::new(path).strip_prefix(cwd) {
                let rest = rest.to_string_lossy();
                forms.extend([rest.replace('\\', "/"), rest.replace('/', "\\")]);
            }
            forms.retain(|f| !f.is_empty());
            forms.dedup();
            vec![Needle::Word(forms)]
        }
        _ if name.starts_with("mcp__") => match name.trim_start_matches("mcp__").rsplit_once("__") {
            Some((server, tool)) => vec![Needle::Word(vec![server.to_owned()]), Needle::Word(vec![tool.to_owned()])],
            None => Vec::new(),
        },
        ("WebFetch", _) => {
            let url = summary.split_once("://").map_or(summary.as_str(), |(_, rest)| rest);
            let host = url.split(['/', '?', '#']).next().unwrap_or_default();
            vec![Needle::Word(vec![summary.trim().to_owned(), host.to_owned()])]
        }
        _ => vec![Needle::Rows(summary.trim().to_owned())],
    };
    let empty = |n: &Needle| match n {
        Needle::Rows(text) => text.trim().is_empty(),
        Needle::Word(forms) => forms.iter().all(|f| f.trim().is_empty()),
    };
    if needles.iter().any(empty) { Vec::new() } else { needles }
}

/// `text` holds `word` with nothing of a longer word or path right before or after it (closing
/// punctuation at the end of a sentence aside).
fn has_word(text: &str, word: &str) -> bool {
    let quote = |c: char| matches!(c, '"' | '\'' | '`' | '(' | ')');
    !word.is_empty()
        && text.match_indices(word).any(|(at, _)| {
            let before = text[..at].chars().next_back().is_none_or(|c| c.is_whitespace() || quote(c));
            let mut after = text[at + word.len()..].chars();
            let ends = match after.next() {
                None => true,
                Some(c) if c.is_whitespace() || quote(c) => true,
                Some('.' | '?' | ':' | ',' | ';') => after.next().is_none_or(char::is_whitespace),
                Some(_) => false,
            };
            before && ends
        })
}

/// Some run of whole rows reads `text`, all whitespace aside.
fn has_rows(rows: &[String], text: &str) -> bool {
    let want = squash(text);
    !want.is_empty()
        && (0..rows.len()).any(|i| {
            let mut run = String::new();
            rows[i..].iter().any(|row| {
                run.push_str(&squash(row));
                run == want
            })
        })
}

/// Reads what the terminal's agent list says into the model, for every place agents show; true
/// when that changed what shows. The screen is parsed again only once the terminal drew something
/// or the agents' names changed since the last read, and never for a session with no agents.
pub(in crate::view::chat) fn sync_listed(pane: &mut crate::view::Pane, term: &crate::term::Term) -> bool {
    use std::hash::{Hash, Hasher};
    if pane.model.agents.is_empty() {
        return false;
    }
    let mut names = std::hash::DefaultHasher::new();
    for agent in &pane.model.agents {
        (&agent.id, &agent.agent_type, &agent.description).hash(&mut names);
    }
    let key = (term.changes, pane.chat.output_epoch, names.finish());
    if pane.chat.listed_read == Some(key) {
        return false;
    }
    pane.chat.listed_read = Some(key);
    #[cfg(test)]
    {
        pane.chat.list_reads += 1;
    }
    background::listed(&pane.model, &term.screen).is_some_and(|listed| pane.model.set_listed(listed))
}

/// The agents the terminal's list shows: see `background::listed`.
#[cfg(test)]
pub(super) fn listed_agents(
    model: &Model,
    screen: &Screen,
) -> Option<std::collections::BTreeMap<String, crate::view::agent_status::Listed>> {
    background::listed(model, screen)
}

/// A subagent may be the one asking: one is running, or the turn started one whose end is unknown.
fn subagent_may_prompt(model: &Model) -> bool {
    let finished = |id: &str| model.agents.iter().any(|a| a.id == id && model.agent_status(a).ended());
    let turn = model.chat.prompt.map_or(0, |p| p.saturating_add(1));
    model.agents.iter().any(|a| model.recorded_agent_status(a).running())
        || model.items.range(ItemId { offset: turn, block: 0 }..).any(|(_, item)| {
            matches!(&item.kind, ItemKind::Tool { name, subagent, .. }
                if (name == "Agent" || name == "Task") && !subagent.as_deref().is_some_and(finished))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Option(usize),
    /// Option `1` of question `0` in an all-on-one-card multi-question or multi-select form.
    FormOption(usize, usize),
    Field,
    /// The "Other" free-text field of question `0` in an all-on-one-card form.
    FormField(usize),
    /// Answer a question with the field's text ("Type something").
    Answer,
    ChatAbout,
    /// Decline a permission prompt, with the field's text as what to do instead.
    Deny,
    Open,
    /// Ctrl+B for the running shell command.
    Background,
    /// Stop the background agent the card offers at this place.
    StopAgent(usize),
    /// Answer Claude Code's "Blocked by auto mode: Run anyway?".
    RunAnyway(run_anyway::Answer),
    /// Put away a card that stopped (a rewind's); nothing is sent.
    Close,
    /// Esc: leave the menu, or decline the question or prompt.
    Escape,
    /// Click the explicitly labelled button that applies the marks in Recently blocked.
    ApplyBlocked,
    /// Send the form's answers.
    Submit,
    /// Confirm or cancel the displayed terminal review, not the transcript form's local review.
    ScreenSubmit,
    ScreenCancel,
    /// Scroll a long permission prompt on (nothing is sent).
    More,
    /// Expand or collapse a long command / file list well (nothing is sent).
    ToggleWell,
    /// In Claude Code's list of blocked calls: Enter on the highlighted call (approve, or unmark).
    Approve,
    /// In that list: `r` on the highlighted call (retry, or make a retry an approval).
    Retry,
    /// Open Claude Code's /permissions dialog (the slash command, under its own checks).
    Review,
    /// Put a sentence asking Claude to retry the denied calls in the message box (nothing is sent).
    AskRetry,
    /// Show or fold the list of denied permissions (nothing is sent).
    Denials(bool),
    /// The preview of question `0`: a press starts a selection in it (nothing is sent).
    Preview(usize),
    /// Copy the shown preview's text for question `0` (nothing is sent).
    CopyPreview(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Then {
    Choose,
    /// Enter on a checkbox. Show the intended state until the terminal acknowledges it.
    Toggle(bool),
    /// Type on the target row, then Enter.
    Type(String),
    /// Type on the target row and leave it there: a multi-select's "Type something" row, where
    /// Enter would clear its box again. The form's Next or Submit row sends it.
    Fill(String),
    /// Choose the row, then put the text in the composer for the next message.
    Chat(String),
    /// Tab to open the prompt's comment field on the row, type, then Enter.
    Amend(String),
    /// Move the highlight to the row and stop: nothing is chosen.
    Rest,
    /// One key on the row that is not Enter.
    Press(&'static [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Moving,
    Opening,
    Typing,
    Sent,
}

/// What a step must find on the screen to go on.
#[derive(Clone, Debug)]
enum Subject {
    Question(Question),
    /// Question `at` of a form, as `form_question` reads it ("Chat about this" and Esc).
    FormQuestion {
        questions: Vec<Question>,
        at: usize,
    },
    /// A form's answers on their way, one checked key at a time.
    Form(FormRun),
    Tool {
        needles: Vec<Needle>,
        choices: Vec<String>,
    },
    Plan {
        choices: Vec<String>,
    },
    /// Any other CLI menu, including an Ask screen without tabs.
    Menu {
        header: String,
        title: String,
        choices: Vec<String>,
    },
    /// A form page or review read from the terminal, including its tabs and displayed answers.
    ScreenForm(Box<MenuShown>),
    /// A menu Chat cannot read: its rows as shown.
    Panel {
        rows: Vec<String>,
    },
    /// A permission prompt read from the screen alone: its rows, question and choices.
    Prompt(prompt::Prompt),
    /// Switch's exact handover Read, bound to its pending tool ID.
    HandoverRead {
        shown: prompt::Prompt,
        path: std::path::PathBuf,
        call: ItemId,
        turn: (u64, Option<u64>),
        /// Its Enter goes although the window takes no writes (`in_place::FirstRead`).
        unattended: bool,
    },
    /// Claude Code's list of blocked calls: its rows with their marks.
    Blocked {
        entries: Vec<String>,
    },
}

#[derive(Clone, Debug)]
struct Step {
    /// The pending call the step answers; `None` for a CLI menu.
    item: Option<ItemId>,
    subject: Subject,
    /// The menu entry, counted from 0.
    target: usize,
    then: Then,
    stage: Stage,
    due: Instant,
    epoch: u64,
}

/// A CLI menu, picker or dialog as last read from the screen, for the card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct MenuShown {
    title: String,
    /// Its numbered choices; empty when Chat cannot read them.
    choices: Vec<String>,
    /// Its rows, shown read-only when there are no choices.
    rows: Vec<String>,
    /// Its footer offers Esc.
    pub(super) esc: bool,
    /// A question of Claude's: the description under each choice (empty for other menus).
    notes: Vec<String>,
    /// It is a question Claude asks, read from the screen.
    pub(super) question: bool,
    /// A question's "Type something" row, and whether it has a box (a multi-select question).
    other: Option<(usize, bool)>,
    /// The unnumbered Next/Submit stop inserted by walk_menu, in terminal order.
    advance: Option<usize>,
    /// A question's own header ("Colour"), for the card's chip; empty when the screen has none.
    header: String,
    form: Option<screens::FormTabs>,
}

/// A click behind an unconfirmed checkbox or custom answer. Only the page that
/// accepted this click may turn it into keys, using the new highlight.
struct MenuIntent {
    target: usize,
    then: Then,
    expires: Instant,
}

impl MenuIntent {
    /// Never invert a box that's already in the requested state or type
    /// into a row that stopped being the custom answer field.
    fn applies_to(&self, menu: &MenuShown) -> bool {
        if self.then == Then::Press(ESC) {
            return menu.esc;
        }
        let Some(choice) = menu.choices.get(self.target) else { return false };
        match self.then {
            Then::Toggle(on) => screens::checkbox(choice).is_some_and(|(checked, _)| checked != on),
            Then::Fill(_) => menu.other == Some((self.target, true)),
            Then::Choose => menu.advance == Some(self.target) || choice.eq_ignore_ascii_case(screens::CHAT_ABOUT),
            _ => false,
        }
    }
}

impl MenuShown {
    /// Whether this reading of the screen is a page of the call's `questions`: the same form, wording
    /// and choices. False when it cannot be told.
    fn asks(&self, questions: &[Question]) -> bool {
        let at = match &self.form {
            Some(form) => {
                let tabs = form.questions.iter().map(|(header, _)| squash(header));
                if !tabs.eq(questions.iter().map(|q| squash(&q.header))) {
                    return false;
                }
                form.current
            }
            None => (simple(questions) && squash(&self.header) == squash(&questions[0].header)).then_some(0),
        };
        let Some(question) = at.and_then(|at| questions.get(at)).filter(|_| self.question) else { return false };
        let options = question.options.len();
        let same = |(i, (shown, option)): (usize, (&String, &claude_switch_core::transcript::QuestionOption))| {
            let label = if question.multi_select {
                screens::checkbox(shown).map(|(_, label)| label)
            } else {
                Some(shown.as_str())
            };
            let note = self.notes.get(i).map_or("", String::as_str);
            label.is_some_and(|label| {
                label_matches(label, &collapse(&option.label)) && whole_choice(label, note, option)
            })
        };
        collapse(&self.title) == collapse(&question.question)
            && self.choices.len() >= options
            && self.choices.iter().zip(&question.options).enumerate().all(same)
            // What follows the choices is the CLI's own, never a choice this call does not have.
            && self.choices.iter().enumerate().skip(options).all(|(i, shown)| {
                self.other.is_some_and(|(other, _)| other == i)
                    || self.advance == Some(i)
                    || shown.starts_with(screens::CHAT_ABOUT)
            })
    }

    fn subject(&self) -> Subject {
        if self.form.is_some() {
            Subject::ScreenForm(Box::new(self.clone()))
        } else if self.choices.is_empty() {
            Subject::Panel { rows: self.rows.clone() }
        } else {
            Subject::Menu { header: self.header.clone(), title: self.title.clone(), choices: self.choices.clone() }
        }
    }

    /// Closing a step alone isn't confirmation. Require exactly the requested
    /// tick change and the same labels and remaining answers before continuing.
    fn confirms_toggle(&self, step: &Step) -> bool {
        let Then::Toggle(on) = step.then else { return false };
        let before = match &step.subject {
            Subject::ScreenForm(old) if old.card_key() == self.card_key() => &old.choices,
            Subject::Menu { header, title, choices } if *header == self.header && *title == self.title => choices,
            _ => return false,
        };
        step.stage == Stage::Sent
            && before.len() == self.choices.len()
            && before.iter().zip(&self.choices).enumerate().all(|(i, (a, b))| {
                if i != step.target {
                    return a == b;
                }
                matches!((screens::checkbox(a), screens::checkbox(b)),
                    (Some((was, old)), Some((now, new))) if was != on && now == on && old == new)
            })
    }

    /// A question of Claude's the terminal shows without "Chat about this" (Claude Code 2.1.340
    /// on), which the card then does not offer either.
    pub(super) fn without_chat_about(&self) -> bool {
        self.question && !self.choices.is_empty() && !self.choices.iter().any(|c| c.starts_with(screens::CHAT_ABOUT))
    }

    /// It only shows information: no choices to pick.
    pub(super) fn panel(&self) -> bool {
        self.choices.is_empty()
    }

    /// Card-identity key for cooldown and focus: preserves the menu/form page's identity —
    /// including which tab/page of a multi-tab terminal form is active — while ignoring mutable
    /// checkbox tick marks and per-tab answered checkmarks so toggling options on the same page
    /// never restarts the card cooldown, yet switching pages always clears focus and restarts it.
    fn card_key(&self) -> MenuKey {
        let mut has_checkboxes = false;
        let mut any_checked = false;
        // The last box before the unnumbered action is the editable answer.
        let custom = self.advance.and_then(|i| i.checked_sub(1));
        let mut notes = self.notes.clone();
        let choices = self
            .choices
            .iter()
            .enumerate()
            .map(|(at, c)| match screens::checkbox(c) {
                Some((checked, rest)) => {
                    has_checkboxes = true;
                    any_checked |= checked;
                    if Some(at) == custom {
                        if let Some(note) = notes.get_mut(at) {
                            note.clear();
                        }
                        (true, String::new())
                    } else {
                        (true, rest.to_owned())
                    }
                }
                None => (false, c.clone()),
            })
            .collect();
        let form_tabs = self
            .form
            .as_ref()
            .map(|f| {
                // Prefer the terminal's exact highlighted tab (or review page). On a colourless screen
                // without tab styling: single-select forms advance the first unticked tab on page
                // change (`f.current`), while multi-select forms tick the current tab before moving on
                // so subtracting 1 when any box on this page is ticked keeps the page index stable
                // across checkbox toggles and bumps it as soon as the next unticked page appears.
                let active_page = if f.current_exact || !has_checkboxes {
                    f.current
                } else {
                    let answered = f.questions.iter().take_while(|(_, a)| *a).count();
                    Some(if any_checked { answered.saturating_sub(1) } else { answered })
                };
                FormTabsKey {
                    questions: f.questions.iter().map(|(label, _)| label.clone()).collect(),
                    active_page,
                    answers: f.answers.clone(),
                }
            })
            .or_else(|| {
                self.advance.map(|_| FormTabsKey {
                    questions: vec![self.header.clone()],
                    active_page: Some(0),
                    answers: Vec::new(),
                })
            });
        MenuKey {
            title: self.title.clone(),
            choices,
            // On a single Ask screen these duplicate the parsed question, including live ticks.
            rows: if self.advance.is_some() { Vec::new() } else { self.rows.clone() },
            esc: self.esc,
            notes,
            question: self.question,
            header: if self.form.is_some() { String::new() } else { self.header.clone() },
            form_tabs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormTabsKey {
    questions: Vec<String>,
    active_page: Option<usize>,
    answers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MenuKey {
    title: String,
    choices: Vec<(bool, String)>,
    rows: Vec<String>,
    esc: bool,
    notes: Vec<String>,
    question: bool,
    header: String,
    form_tabs: Option<FormTabsKey>,
}

impl MenuKey {
    /// A review includes its answers in its title. Its own exact-screen
    /// check waits for the clicked review, even across a partial redraw.
    fn replaces_question(&self, old: &Self, step: Option<&Step>) -> bool {
        if !old.question || !self.question || old.form_tabs.as_ref().is_some_and(|f| !f.answers.is_empty()) {
            return false;
        }
        if old.title != self.title
            || old.header != self.header
            || old.form_tabs != self.form_tabs
            || old.choices.len() != self.choices.len()
        {
            return true;
        }
        // Typing into a single-select replaces the custom row itself.
        let typing = step.filter(|s| s.stage == Stage::Typing && matches!(s.then, Then::Type(_))).map(|s| s.target);
        old.choices.iter().zip(&self.choices).enumerate().any(|(i, (a, b))| a != b && Some(i) != typing)
    }
}

/// The menu, panel or question the screen shows, as the menu card reads it: a question's preview
/// box beside its choices is not part of it. The card is built from this reading, and every key
/// a click on it writes is checked against the same reading.
fn menu_panel(screen: &Screen) -> Option<screens::Panel> {
    match screens::question_view(screen) {
        std::borrow::Cow::Owned(view) => {
            screens::panel(&view).filter(|p| p.question).or_else(|| screens::panel(screen))
        }
        std::borrow::Cow::Borrowed(_) => screens::panel(screen),
    }
}

fn shown_menu(panel: &screens::Panel) -> MenuShown {
    let choices = panel.menu.as_ref().map(screens::Menu::texts).unwrap_or_default();
    let question = panel.question;
    // Only the row as the CLI first draws it: once it holds text it is an answer, not the field.
    let other = choices.iter().position(|c| pristine(false, c) || pristine(true, c)).filter(|_| question);
    let other = other.map(|at| (at, screens::checkbox(&choices[at]).is_some()));
    let advance = panel.menu.as_ref().filter(|_| question).and_then(|menu| {
        menu.entries.iter().position(|entry| {
            screens::SUBMIT_ROWS.contains(&entry.text.as_str()) && menu.lines.get(entry.row) == Some(&entry.text)
        })
    });
    MenuShown {
        title: panel.title.clone(),
        choices,
        rows: panel.rows.clone(),
        esc: panel.esc,
        notes: panel.notes.clone(),
        question,
        other,
        advance,
        header: panel.header.clone(),
        form: panel.form.clone(),
    }
}

fn menu_shown(screen: &Screen) -> Option<MenuShown> {
    menu_panel(screen).as_ref().map(shown_menu)
}

/// A permission prompt as last read from the screen, for the card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Shown {
    question: String,
    body: Vec<String>,
    choices: Vec<String>,
    /// The decline choice for a comment, and whether the comment is the CLI's Tab field.
    deny: Option<usize>,
    amend: bool,
    /// The prompt names this tool call.
    matched: bool,
}

/// Identifies the subject currently shown on a docked card so [`Card::card_gen`] bumps whenever a
/// new card appears (triggering the 500 ms input cooldown and clearing keyboard focus), while
/// staying stable across in-card interactions such as picking options, typing or expanding the well.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum CardKey {
    #[default]
    None,
    Stream {
        request: String,
        prompt: Option<prompt::Prompt>,
        shown: Option<Shown>,
    },
    Rewind(bool),
    Prompt(prompt::Prompt),
    Blocked {
        entries: Vec<String>,
        detail: Vec<String>,
    },
    Item {
        generation: u64,
        item: ItemId,
        shown: Option<Shown>,
    },
    Menu(Box<MenuKey>),
}

#[derive(Default)]
pub(super) struct Card {
    revision: u64,
    pub(super) painted_revision: Option<(u64, usize)>,
    /// Incremented whenever a new card subject replaces the previous one.
    pub(super) card_gen: u64,
    /// One entrance for the whole form. Input still re-arms on a different page.
    pub(super) appearance_gen: u64,
    /// The `card_gen` last painted on screen (`None` before any frame has painted a docked card).
    pub(super) painted_gen: Option<u64>,
    /// Cooldown deadline (`now + ARM_DELAY`) while a newly appeared card ignores clicks and keys.
    pub(super) armed_at: Option<Instant>,
    /// Quiet status notice when a click or key arrived during the cooldown.
    pub(super) cooling_notice: bool,
    /// Quiet status notice when Enter was pressed before focusing a control with Tab or arrows.
    pub(super) focus_notice: bool,
    /// Currently focused control on the card (always `None` on a newly appeared card).
    pub(super) focus_target: Option<Hit>,
    /// Ordered focusable controls recorded during the last paint, with optional body-scroll span.
    pub(super) focus_stops: Vec<(Hit, Option<(f32, f32)>)>,
    card_key: CardKey,
    pub(super) field: TextField,
    /// The field's text rectangle as last drawn, for the pointer.
    hit: Option<FieldHit>,
    pub(super) focus: bool,
    step: Option<Step>,
    queued: VecDeque<MenuIntent>,
    sending_at: Option<Instant>,
    error: Option<&'static str>,
    item: Option<ItemId>,
    failed: bool,
    pub(in crate::view::chat) rect: Rect,
    shown: Option<Shown>,
    /// A permission prompt the pending call's card does not cover, read from the screen alone.
    prompt: Option<prompt::Prompt>,
    prompt_view: prompt::View,
    /// Claude Code's list of the calls auto mode blocked (/permissions), read from the screen.
    blocked: Option<blocked::Shown>,
    blocked_view: blocked::View,
    /// "Blocked by auto mode: Run anyway?" over the CLI's input box, read from the screen.
    run_anyway: Option<run_anyway::Shown>,
    run_view: run_anyway::View,
    /// The dialog has the keys, even if not fully readable or shown in Chat.
    blocked_live: bool,
    /// The current turn's denied permissions, from the transcript, and how the card shows them.
    denials: Vec<denials::Denied>,
    denials_watch: denials::Watch,
    /// The card laid out is the denials' (no other card wanted the room).
    denials_only: bool,
    /// A CLI menu with no question or permission card for it.
    pub(super) menu: Option<MenuShown>,
    /// The screen form the last frame's hits were drawn for, not the latest terminal reading.
    painted_form: Option<MenuShown>,
    /// The running shell call the CLI offers to move to the background.
    background: Option<background::Shell>,
    /// A key went nowhere while the card stood in the composer's place: the card says so once.
    typed_away: bool,
    /// The parts of the card as last laid out, which are drawn.
    laid: Option<Vec<cards::Part>>,
    /// The card's whole height, before it was fitted to its room, and how far it is scrolled.
    natural: f32,
    /// The height kept while a question is answered. It does not shrink
    /// between its parts or after a choice, so a click lands
    /// where it was aimed (owner, 2026-12-04: the card jumped from big to normal and back).
    /// Keyed also by the card's width and scale: another layout measures again. Only the card's
    /// box uses it; `natural` stays the content's own height (for the wheel).
    tallest: Option<(KeptKey, f32)>,
    scroll: f32,
    /// Scroll offset and expanded toggle for a permission card's command/file well.
    pub(super) well_scroll: f32,
    pub(super) well_expanded: bool,
    /// Last painted well geometry and overflow, for wheel routing.
    pub(super) well_rect: Option<Rect>,
    pub(super) well_over: f32,
    /// Measured monospace character width for wrapping well lines (0 before first paint).
    pub(super) well_mono: f32,
    /// The scale the card was last painted at (0 before the first paint), and that it changed:
    /// the question is measured at it.
    painted_scale: f32,
    pub(super) relayout: bool,
    /// The line over another card that keeps the current turn's denials counted (0 without).
    denied_row: f32,
    /// "Run in background" was offered in the last frame and the command's own line could not
    /// show it (scrolled away, folded into a group): the card offers it. False until a frame
    /// found so, so a new offer is taken to be on its line and lays out no card first, which
    /// the conversation then drew over (owner, 2026-12-03: a card flashed for each command that
    /// ran a few seconds).
    pub(super) offer_off_line: bool,
    /// A Ctrl+B in flight: for which call, until when, and the output it was written after.
    background_step: Option<(background::Shell, Instant, u64)>,
    /// The background agents the CLI's list shows running, which Chat can stop.
    agents: Vec<background::AgentOffer>,
    /// A Stop agent in flight. It outlives the pending call: the main turn may move on meanwhile.
    agent_step: Option<background::AgentStep>,
    /// JSON mode: the tasks whose stop was asked for, until they leave the list.
    stopping_tasks: Vec<String>,
    /// JSON mode: the request the card answers (the conversation's card or the prompt card). A
    /// click answers this request and no other; the revision changes whenever it does.
    stream_request: Option<String>,
    /// JSON mode: the call (`tool_use_id`) the conversation's card was paired with. Its content
    /// and a click's answer are built from this call, never from whichever call is pending last:
    /// with two calls in one message they differ (review, 2026-12-03).
    pub(super) stream_call: Option<String>,
    /// JSON mode: the question or plan call built from its request's input, for when the
    /// transcript does not show the call (yet). [`card_call`] falls back to it.
    pub(super) stream_tool: Option<ItemKind>,
    /// The card belongs to a JSON tab: there is no terminal, so no card offers to open one.
    pub(super) json: bool,
    /// The task each background row's Stop named when last painted (JSON mode): a Stop answers
    /// the task it was drawn for, never the one that moved into its place.
    painted_tasks: Vec<Option<String>>,
    /// A message to an agent, or Back to the main session, through the agent list in flight.
    agent_send: Option<agent_send::Step>,
    /// The agent Chat left Claude Code showing (its input then sends to that agent), until Back
    /// brings it to the main session again.
    pub(super) cli_agent: Option<String>,
    /// A rewind from a prompt bubble, from its first Esc until it is done or its card is closed.
    rewind: Option<rewind::Rewind>,
    /// The pending call's offset while Chat may answer it: its drawer stays closed.
    pub(super) answerable: Option<u64>,
    /// The card answers a permission prompt, not a question.
    pub(super) approval: bool,
    /// Text a "Chat about this" or "No, and tell Claude" answer left for the composer, until it
    /// lands there (once the composer is empty).
    pub(super) held: Option<String>,
    /// The notice a click got because other keys were on their way: it goes when they have.
    busy: Option<&'static str>,
    /// What the user picked in a form's card.
    pub(super) form: Picks,
    /// The form's question the terminal shows (the number of questions for its review), read as
    /// before every key; `None` when the screen shows none of them.
    pub(super) form_shown: Option<usize>,
    /// The terminal shows the question without "Chat about this" (Claude Code 2.1.340 on): the
    /// card does not offer it either. False while the screen shows no question.
    pub(super) no_chat_about: bool,
    /// The previews of the question's options, as the card shows them (one pane per question with previews).
    pub(in crate::view::chat) previews: preview::State,
    /// Last painted body viewport height, for scrolling an unanswered form question into view.
    pub(super) body_h: f32,
    /// The card stands in the composer's place: it waits for an answer, and nothing is sent
    /// past it. (The denied permissions and the background agents sit over the composer.)
    docked: bool,
    /// How much of the card's detail fits the window.
    density: cards::Density,
    /// The colours of added and removed lines, for an edit a prompt asks about.
    pub(super) colours: Option<crate::view::look::Diff>,
}

/// A form's answers as picked in the card, per question. All questions appear on one card and
/// each owns its own "Other" free-text field; nothing reaches the terminal before Submit.
#[derive(Default)]
pub(super) struct Picks {
    /// Exact `(question, option_labels)` for each slot so source swaps for the same request
    /// preserve answers only on exact unique matches.
    sig: Vec<(String, Vec<String>)>,
    pub(super) chosen: Vec<Vec<bool>>,
    pub(super) fields: Vec<TextField>,
    pub(super) hits: Vec<Option<FieldHit>>,
    pub(super) missing: Vec<bool>,
    /// Questions whose previous selection(s) were dropped during a source-swap remap and must be
    /// explicitly re-answered before Submit will send the form.
    pub(super) needs_review: Vec<bool>,
    /// Which question's "Other" field currently has keyboard focus when `Card::focus` is true.
    pub(super) active_field: Option<usize>,
    /// Top and bottom y offset (relative to body start) of each question block, as last painted.
    pub(super) spans: Vec<(f32, f32)>,
}

impl Picks {
    /// Fits the form's storage to `questions`, keeping existing picks and "Other" text only when
    /// question text and option labels have a unique exact match (no space-squashing and no
    /// guessing on ambiguous duplicates). If ANY selection of a question cannot be remapped
    /// uniquely and exactly, that question's entire answer is cleared and marked missing /
    /// needing review so Submit never silently sends a partial multi-select answer. Returns the
    /// first question index whose answer was dropped, if any.
    pub(super) fn fit(&mut self, questions: &[Question]) -> Option<usize> {
        let new_sig: Vec<(String, Vec<String>)> = questions
            .iter()
            .map(|q| (q.question.clone(), q.options.iter().map(|o| o.label.clone()).collect()))
            .collect();
        if self.sig == new_sig
            && self.chosen.len() == questions.len()
            && self.fields.len() == questions.len()
            && self.needs_review.len() == questions.len()
            && self.chosen.iter().zip(questions).all(|(chosen, q)| chosen.len() == q.options.len())
        {
            return None;
        }
        let mut old = std::mem::take(self);
        let mut chosen: Vec<Vec<bool>> = questions.iter().map(|q| vec![false; q.options.len()]).collect();
        let mut fields: Vec<TextField> = (0..questions.len())
            .map(|_| {
                let mut f = TextField::new();
                f.set_undo(true);
                f
            })
            .collect();
        let mut missing = vec![false; questions.len()];
        let mut needs_review = vec![false; questions.len()];
        let mut spans = vec![(0.0, 0.0); questions.len()];
        let mut active_field = None;
        let mut old_matched = vec![false; old.sig.len()];
        let mut new_matched = vec![false; questions.len()];
        let mut first_dropped: Option<usize> = None;

        for (new_qi, (new_q, new_opts)) in new_sig.iter().enumerate() {
            let new_q_unique = new_sig.iter().filter(|(q, _)| q == new_q).count() == 1;
            let mut old_matches = old.sig.iter().enumerate().filter(|(_, (oq, _))| oq == new_q);
            let old_qi = match (new_q_unique, old_matches.next(), old_matches.next()) {
                (true, Some((i, _)), None) => i,
                _ => continue,
            };
            old_matched[old_qi] = true;
            new_matched[new_qi] = true;
            if let Some(&old_span) = old.spans.get(old_qi) {
                spans[new_qi] = old_span;
            }
            let mut mapped_row = vec![false; new_opts.len()];
            let mut dropped_selection = false;
            if let (Some(old_chosen), Some((_, old_opts))) = (old.chosen.get(old_qi), old.sig.get(old_qi)) {
                let picked_count = old_chosen.iter().filter(|&&on| on).count();
                if !questions[new_qi].multi_select && picked_count > 1 {
                    dropped_selection = true;
                } else {
                    for (old_oi, &on) in old_chosen.iter().enumerate() {
                        if !on {
                            continue;
                        }
                        let Some(old_label) = old_opts.get(old_oi) else {
                            dropped_selection = true;
                            continue;
                        };
                        if old_opts.iter().filter(|l| *l == old_label).count() != 1 {
                            dropped_selection = true;
                            continue;
                        }
                        let mut new_matches = new_opts.iter().enumerate().filter(|(_, nl)| *nl == old_label);
                        if let (Some((new_oi, _)), None) = (new_matches.next(), new_matches.next()) {
                            mapped_row[new_oi] = true;
                        } else {
                            dropped_selection = true;
                        }
                    }
                }
            }
            if dropped_selection {
                // Drop the entire answer for this question (never keep a partial multi-select or
                // lone Other text) and require the user to review and re-answer before Submit.
                missing[new_qi] = true;
                needs_review[new_qi] = true;
                first_dropped.get_or_insert(new_qi);
                continue;
            }
            chosen[new_qi] = mapped_row;
            if let Some(old_field) = old.fields.get_mut(old_qi) {
                fields[new_qi] = std::mem::take(old_field);
                fields[new_qi].set_undo(true);
            }
            if let Some(&old_missing) = old.missing.get(old_qi) {
                missing[new_qi] = old_missing;
            }
            if let Some(&old_review) = old.needs_review.get(old_qi) {
                needs_review[new_qi] = old_review;
            }
            if old.active_field == Some(old_qi) {
                active_field = Some(new_qi);
            }
        }
        // If any previously answered question disappeared or became ambiguous by question text,
        // mark every unmatched question in the new list as needing review so Submit refuses.
        let lost_unmatched_answer = old.sig.iter().enumerate().any(|(old_qi, _)| {
            !old_matched[old_qi]
                && (old.chosen.get(old_qi).is_some_and(|r| r.iter().any(|&on| on))
                    || old.fields.get(old_qi).is_some_and(|f| !collapse(f.text()).is_empty()))
        });
        if lost_unmatched_answer {
            for new_qi in 0..questions.len() {
                if !new_matched[new_qi] {
                    if let Some(&old_span) = old.spans.get(new_qi) {
                        spans[new_qi] = old_span;
                    }
                    missing[new_qi] = true;
                    needs_review[new_qi] = true;
                    first_dropped.get_or_insert(new_qi);
                }
            }
        }
        *self = Picks {
            sig: new_sig,
            chosen,
            fields,
            hits: vec![None; questions.len()],
            missing,
            needs_review,
            active_field,
            spans,
        };
        first_dropped
    }

    /// First non-empty text across the form's fields (preferring the active field).
    pub(super) fn any_text(&self) -> String {
        if let Some(i) = self.active_field
            && let Some(f) = self.fields.get(i)
        {
            let t = collapse(f.text());
            if !t.is_empty() {
                return t;
            }
        }
        for f in &self.fields {
            let t = collapse(f.text());
            if !t.is_empty() {
                return t;
            }
        }
        String::new()
    }
}

/// One question's answer: the chosen options, in order, and the typed text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Answer {
    picks: Vec<usize>,
    text: Option<String>,
}

/// A form being answered: every key waits for the screen to show what the last one should have
/// led to.
#[derive(Clone, Debug)]
struct FormRun {
    questions: Vec<Question>,
    answers: Vec<Answer>,
    expect: Expect,
    /// What to say when the screen does not show `expect` in time.
    why: &'static str,
}

/// What the screen must show before the next key of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Expect {
    /// Question `at`, as it opens.
    Opened(usize),
    /// Question `at` with the highlight on `cursor`, these boxes and this "Type something" row.
    Shows { at: usize, cursor: usize, marks: Vec<bool>, other: String },
    /// Question `at` with `text` typed on its "Type something" row, highlighted.
    Typed { at: usize, cursor: usize, marks: Vec<bool>, text: String },
    /// The review, with the highlight on this entry (any while it opens).
    Review(Option<usize>),
    /// Enter went on "Submit answers".
    Submitted,
}

impl Card {
    /// The card has room in the conversation.
    pub(super) fn visible(&self) -> bool {
        self.rect.h > 0.0
    }

    /// The card stands where the composer is: the composer is not drawn and takes no input, and
    /// its draft is kept for when the card is gone.
    pub(in crate::view::chat) fn docked(&self) -> bool {
        self.docked && self.visible()
    }

    /// The scale the card is measured at: the one it was last painted at.
    pub(super) fn scale(&self) -> f32 {
        if self.painted_scale > 0.0 { self.painted_scale } else { 1.0 }
    }

    /// How far the card is scrolled, kept within `over` (how much taller it is than its room).
    pub(super) fn scroll_parts(&mut self, over: f32) -> f32 {
        self.scroll = self.scroll.clamp(0.0, over.max(0.0));
        self.scroll
    }

    /// The wheel over a scrollable command/file well: true when the well scrolled.
    pub(in crate::view::chat) fn wheel_well(&mut self, x: f32, y: f32, dy: f32) -> bool {
        let Some(well) = self.well_rect else { return false };
        if !well.contains(x, y) || self.well_over <= 0.5 {
            return false;
        }
        let delta = if dy.abs() <= 2.0 { if dy < 0.0 { cards::WHEEL_STEP } else { -cards::WHEEL_STEP } } else { -dy };
        let next = (self.well_scroll + delta).clamp(0.0, self.well_over);
        if (next - self.well_scroll).abs() > 0.25 {
            self.well_scroll = next;
            return true;
        }
        false
    }

    /// Toggles the well between bounded collapsed height and expanded height.
    pub(super) fn toggle_well(&mut self) {
        self.well_expanded = !self.well_expanded;
        if !self.well_expanded {
            self.well_scroll = 0.0;
        }
        self.laid = None;
        self.relayout = true;
    }

    /// The wheel over a card taller than its room: true when the card took it.
    pub(in crate::view::chat) fn wheel_card(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if !self.rect.contains(x, y) || self.natural <= self.rect.h {
            return false;
        }
        let over = (self.natural - self.rect.h).max(0.0).floor();
        let step = if dy < 0.0 { cards::WHEEL_STEP } else { -cards::WHEEL_STEP };
        self.scroll = (self.scroll + step).clamp(0.0, over);
        true
    }

    /// A key was typed while the card stands in the composer's place, where nothing takes it.
    pub(in crate::view::chat) fn note_typed_away(&mut self) {
        self.typed_away = true;
    }

    /// What the card says after a key went nowhere: where typing goes, once.
    pub(super) fn typed_hint(&self) -> Option<&'static str> {
        self.typed_away.then_some(TYPED_AWAY)
    }

    /// Quiet card-level guard notices (cooldown or Enter focus guard), ahead of `TYPED_AWAY`.
    pub(super) fn guard_notice(&self) -> Option<&'static str> {
        if self.cooling_notice {
            Some(COOLING_NOTICE)
        } else if self.focus_notice {
            Some(ENTER_GUARD_NOTICE)
        } else {
            None
        }
    }

    /// Bumps [`Self::card_gen`] and resets cooldown/focus whenever the shown card subject changes.
    fn sync_card_key(&mut self, key: CardKey) {
        if self.card_key != key {
            let same_form = match (&self.card_key, &key) {
                (CardKey::Menu(old), CardKey::Menu(new)) => old
                    .form_tabs
                    .as_ref()
                    .zip(new.form_tabs.as_ref())
                    .is_some_and(|(a, b)| a.questions == b.questions && a.active_page != b.active_page),
                _ => false,
            };
            if !same_form {
                self.appearance_gen = self.appearance_gen.wrapping_add(1);
            }
            if let (CardKey::Menu(old), CardKey::Menu(new)) = (&self.card_key, &key)
                && new.replaces_question(old, self.step.as_ref())
            {
                self.scroll = 0.0;
                self.field = TextField::default();
                self.hit = None;
                self.error = None;
                self.busy = None;
                self.typed_away = false;
                self.step.take_if(|step| matches!(step.subject, Subject::Menu { .. } | Subject::ScreenForm(_)));
            }
            // A deferred Escape must never follow a disappearing page.
            self.step.take_if(|step| step.then == Then::Press(ESC));
            self.queued.clear();
            self.card_key = key;
            self.card_gen = self.card_gen.wrapping_add(1);
            self.armed_at = None;
            self.cooling_notice = false;
            self.focus_notice = false;
            self.focus_target = None;
            self.focus = false;
            self.form.active_field = None;
            self.focus_stops.clear();
        }
    }

    /// True while a newly painted docked card is still in its first [`ARM_DELAY`] half-second (or a
    /// new docked card replaced a previously painted one and has not been painted yet). Never true
    /// when no docked card is active (such as a denial strip or background strip over the composer).
    pub(super) fn is_cooling(&self, now: Instant) -> bool {
        if self.card_key == CardKey::None {
            return false;
        }
        self.armed_at.is_some_and(|at| now < at) || self.painted_gen.is_some_and(|g| g != self.card_gen)
    }

    /// True when a pointer press or click on `hit` must be ignored because the card is cooling.
    /// Used on both mouse-down and activation so a press started during cooldown never acts on release.
    pub(super) fn press_blocked_by_cooldown(&self, hit: Hit, now: Instant) -> bool {
        !matches!(hit, Hit::Preview(_) | Hit::CopyPreview(_) | Hit::Denials(_) | Hit::More)
            && self.blocked.is_none()
            && self.is_cooling(now)
    }

    /// Clears the cooldown once `now` reaches `armed_at`. Returns true when state changed.
    pub(super) fn expire_cooldown(&mut self, now: Instant) -> bool {
        if self.armed_at.is_some_and(|at| now >= at) {
            self.armed_at = None;
            self.cooling_notice = false;
            return true;
        }
        false
    }

    /// Records a focusable control in visual paint order (deduplicated by [`Hit`]).
    pub(super) fn push_focus_stop(&mut self, hit: Hit, span: Option<(f32, f32)>) {
        if !self.focus_stops.iter().any(|(h, _)| *h == hit) {
            self.focus_stops.push((hit, span));
        }
    }

    /// Ordered focus stops: from the last paint when available, else derived from card state so
    /// keyboard navigation works identically in headless unit tests.
    fn focus_stops_for(&self, model: &Model) -> Vec<(Hit, Option<(f32, f32)>)> {
        if !self.focus_stops.is_empty() {
            let mut stops = self.focus_stops.clone();
            if self.answer_pending() {
                stops.retain(|(hit, _)| !matches!(hit, Hit::Field | Hit::Answer));
            }
            // On Ask screens without "Chat about this", the unnumbered
            // action used to follow the options, before the custom field.
            // Keep that keyboard order and the button's actual scroll span.
            if let Some(at) = self.menu.as_ref().filter(|m| m.without_chat_about()).and_then(|m| m.advance)
                && let Some(field) = stops.iter().position(|(hit, _)| *hit == Hit::Field)
                && let Some(button) = stops.iter().position(|(hit, _)| *hit == Hit::Option(at))
                && field < button
            {
                stops[field..=button].rotate_right(1);
            }
            return stops;
        }
        let mut stops = Vec::new();
        if let Some(rewind) = &self.rewind
            && rewind_shown(self, model)
        {
            if let Some(actions) = &rewind.actions {
                for i in 0..actions.choices.len() {
                    stops.push((Hit::Option(i), None));
                }
            }
            if rewind.choosing() {
                stops.push((Hit::Escape, None));
            }
            return stops;
        }
        if let Some(prompt) = &self.prompt {
            for i in 0..prompt.choices.len() {
                stops.push((Hit::Option(i), None));
            }
            stops.push((Hit::Escape, None));
            return stops;
        }
        if let Some(blocked) = &self.blocked {
            for i in 0..blocked.entries.len() {
                stops.push((Hit::Option(i), None));
            }
            stops.push((Hit::Approve, None));
            stops.push((Hit::Retry, None));
            if blocked.marked() {
                stops.push((Hit::ApplyBlocked, None));
            } else {
                stops.push((Hit::Escape, None));
            }
            return stops;
        }
        match card_call(self, model).map(|p| p.kind) {
            Some(Kind::Question(Some(questions))) if !questions.is_empty() => {
                if form(questions) {
                    for (qi, q) in questions.iter().enumerate() {
                        for oi in 0..q.options.len() {
                            stops.push((Hit::FormOption(qi, oi), None));
                        }
                        if !q.options.iter().any(|o| !o.preview.is_empty()) {
                            stops.push((Hit::FormField(qi), None));
                        }
                    }
                    stops.push((Hit::Submit, None));
                } else {
                    let q = &questions[0];
                    for oi in 0..q.options.len() {
                        stops.push((Hit::Option(oi), None));
                    }
                    if !q.options.iter().any(|o| !o.preview.is_empty()) {
                        stops.push((Hit::Field, None));
                        stops.push((Hit::Answer, None));
                    }
                }
                if self.answerable.is_some() && self.step.is_none() {
                    stops.push((Hit::Escape, None));
                }
            }
            Some(Kind::Tool(_)) if self.shown.is_some() => {
                if let Some(shown) = &self.shown {
                    for i in 0..shown.choices.len() {
                        stops.push((Hit::Option(i), None));
                    }
                    if shown.deny.is_some() {
                        stops.push((Hit::Field, None));
                        stops.push((Hit::Deny, None));
                    }
                    if self.answerable.is_some() && self.step.is_none() {
                        stops.push((Hit::Escape, None));
                    }
                }
            }
            _ => {
                if let Some(menu) = &self.menu {
                    if menu.form.as_ref().is_some_and(|f| !f.answers.is_empty()) {
                        stops.push((Hit::ScreenCancel, None));
                        stops.push((Hit::ScreenSubmit, None));
                    } else {
                        for i in 0..menu.choices.len() {
                            stops.push((Hit::Option(i), None));
                        }
                        if menu.other.is_some() && !self.answer_pending() {
                            stops.push((Hit::Field, None));
                            stops.push((Hit::Answer, None));
                        }
                    }
                    if menu.esc {
                        stops.push((Hit::Escape, None));
                    }
                }
            }
        }
        stops
    }
}

impl Chat {
    /// Give the field exclusive keyboard focus. A focused drawer gets keys before the card.
    pub(super) fn focus_question_field(&mut self, qi: Option<usize>) {
        if qi.is_none() && self.question.answer_pending() {
            return;
        }
        self.drawer_focus = false;
        self.question.focus = true;
        self.question.form.active_field = qi;
        self.question.focus_target = Some(qi.map_or(Hit::Field, Hit::FormField));
    }

    /// Moves keyboard focus across the card's interactive controls (`Tab` / arrows).
    fn step_focus(&mut self, model: &Model, forward: bool, wrap: bool) -> bool {
        let stops = self.question.focus_stops_for(model);
        if stops.is_empty() {
            return false;
        }
        let next = match self.question.focus_target.and_then(|cur| stops.iter().position(|(h, _)| *h == cur)) {
            None => {
                if forward {
                    0
                } else {
                    stops.len() - 1
                }
            }
            Some(i) if forward => {
                if i + 1 < stops.len() {
                    i + 1
                } else if wrap {
                    0
                } else {
                    i
                }
            }
            Some(i) => {
                if i > 0 {
                    i - 1
                } else if wrap {
                    stops.len() - 1
                } else {
                    0
                }
            }
        };
        let (hit, span) = stops[next];
        self.apply_focus_target(hit, span);
        true
    }

    /// Applies `hit` as the card's keyboard-focused control, syncing text-field focus, previews
    /// and scroll position.
    fn apply_focus_target(&mut self, hit: Hit, span: Option<(f32, f32)>) {
        self.question.focus_notice = false;
        self.question.typed_away = false;
        match hit {
            Hit::Field => self.focus_question_field(None),
            Hit::FormField(qi) => self.focus_question_field(Some(qi)),
            _ => {
                self.question.focus_target = Some(hit);
                self.question.focus = false;
                self.question.form.active_field = None;
            }
        }
        let card = &mut self.question;
        match hit {
            Hit::Option(at) => card.previews.hover(at),
            Hit::FormOption(qi, at) => card.previews.hover_for(qi, at),
            _ => {}
        }
        if let Some((top, bottom)) = span
            && bottom > top
            && card.body_h > 0.0
        {
            let over = (card.natural - card.rect.h).max(0.0).floor();
            if over > 0.5 {
                if top < card.scroll {
                    card.scroll = top.clamp(0.0, over);
                } else if bottom > card.scroll + card.body_h {
                    card.scroll = (bottom - card.body_h).clamp(0.0, over);
                }
            }
        }
    }
}

impl Card {
    /// Something wants a card in the composer's place: a CLI menu, a permission prompt read from
    /// the screen or for the pending call, or Claude's pending question. A new session's
    /// greeting then gives way, so the card is laid out at the window's foot.
    pub(in crate::view::chat) fn asks(&self, model: &Model) -> bool {
        self.menu.is_some()
            || self.prompt.is_some()
            || self.shown.is_some()
            || self.blocked.is_some()
            || matches!(card_call(self, model).map(|p| p.kind), Some(Kind::Question(_)))
    }

    /// These cards have a live screen boundary; the transcript's question still needs one for
    /// the context strip, even when its call supplied the card's details.
    pub(super) fn has_screen_context(&self, model: &Model) -> bool {
        self.asks(model) || rewind_shown(self, model)
    }

    /// Whether any text field on the card currently holds text.
    pub(super) fn has_text(&self) -> bool {
        !self.field.text().is_empty() || self.form.fields.iter().any(|f| !f.text().is_empty())
    }

    /// The answer field and where it was last drawn, for the pointer.
    pub(super) fn field_parts(&mut self) -> (&mut TextField, Option<FieldHit>) {
        self.field.set_undo(true);
        (&mut self.field, self.hit)
    }

    /// Question `qi`'s "Other" field and where it was last drawn, for the pointer.
    pub(super) fn form_field_parts(&mut self, qi: usize) -> Option<(&mut TextField, Option<FieldHit>)> {
        let field = self.form.fields.get_mut(qi)?;
        field.set_undo(true);
        let hit = self.form.hits.get(qi).copied().flatten();
        Some((field, hit))
    }

    /// The answer field's text changed through its menu: what an edit by a key does next.
    pub(super) fn field_edited(&mut self) {
        self.error = None;
    }

    /// Question `qi`'s "Other" field changed: clear error, missing flag, and (for single-choice)
    /// any selected radio option once custom text is typed.
    pub(super) fn fit_form(&mut self, questions: &[Question]) {
        if let Some(bad_qi) = self.form.fit(questions) {
            self.error = Some(RECHECK_ANSWER);
            self.scroll_question_into_view(bad_qi);
        }
    }

    pub(super) fn form_field_edited(&mut self, qi: usize, model: &Model) {
        self.error = None;
        if let Some(m) = self.form.missing.get_mut(qi) {
            *m = false;
        }
        if let Some(r) = self.form.needs_review.get_mut(qi) {
            *r = false;
        }
        let non_empty = self.form.fields.get(qi).is_some_and(|f| !f.text().trim().is_empty());
        if non_empty
            && let Some(Kind::Question(Some(questions))) = card_call(self, model).map(|p| p.kind)
            && questions.get(qi).is_some_and(|q| !q.multi_select)
            && let Some(row) = self.form.chosen.get_mut(qi)
        {
            row.fill(false);
        }
    }

    /// Scrolls the form card so question `qi` is inside the visible viewport.
    pub(super) fn scroll_question_into_view(&mut self, qi: usize) {
        let Some(&(top, bottom)) = self.form.spans.get(qi) else { return };
        if bottom <= top || self.body_h <= 0.0 {
            return;
        }
        let over = (self.natural - self.rect.h).max(0.0).floor();
        if over <= 0.5 {
            return;
        }
        if top < self.scroll {
            self.scroll = top.clamp(0.0, over);
        } else if bottom > self.scroll + self.body_h {
            self.scroll = (bottom - self.body_h).clamp(0.0, over);
        }
    }

    fn answer_pending(&self) -> bool {
        self.step.as_ref().is_some_and(|s| matches!(s.then, Then::Fill(_)))
            || self.queued.iter().any(|i| matches!(i.then, Then::Fill(_)))
    }

    fn lock_answer(&mut self) {
        self.hit = None;
        self.focus = false;
        self.focus_target = None;
    }

    fn can_skip_pending(&self) -> bool {
        self.menu.as_ref().is_some_and(|menu| menu.esc && menu.advance.is_some())
            && self.step.as_ref().is_some_and(|step| {
                step.then != Then::Press(ESC)
                    && (step.stage == Stage::Moving || matches!(step.then, Then::Toggle(_) | Then::Fill(_)))
            })
            && self.queued.front().is_none_or(|i| i.then != Then::Press(ESC))
    }

    /// Cancel unsent answers immediately. After arrows, replace the intended
    /// action at the highlight. After Enter or typing, wait for its exact echo.
    fn skip_pending(&mut self) {
        self.queued.clear();
        self.error = None;
        let step = self.step.as_mut().expect("skippable step");
        if step.stage == Stage::Moving {
            step.then = Then::Press(ESC);
        } else {
            self.queued.push_back(MenuIntent { target: step.target, then: Then::Press(ESC), expires: step.due });
        }
    }

    /// Repeated clicks invert the last visible value, including unsent clicks.
    fn checked(&self, menu: &MenuShown, at: usize, actual: bool) -> bool {
        for intent in self.queued.iter().rev() {
            if intent.target == at
                && let Then::Toggle(on) = intent.then
            {
                return on;
            }
        }
        if let Some(step) = &self.step
            && step.target == at
            && let Then::Toggle(on) = step.then
        {
            let same = match &step.subject {
                Subject::ScreenForm(original) => original.as_ref() == menu,
                Subject::Menu { header, title, choices } => {
                    *header == menu.header && *title == menu.title && *choices == menu.choices
                }
                _ => false,
            };
            if same {
                return on;
            }
        }
        actual
    }

    fn begin_step(&mut self, step: Step, now: Instant) {
        if matches!(step.then, Then::Fill(_)) {
            self.lock_answer();
        }
        self.sending_at = (self.menu.as_ref().is_some_and(|m| m.question)
            || matches!(step.subject, Subject::Question(_) | Subject::Form(_) | Subject::FormQuestion { .. }))
        .then_some(now + SENDING_DELAY);
        self.step = Some(step);
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let candidates = [
            self.armed_at,
            self.step.as_ref().and(self.sending_at),
            self.step.as_ref().map(|step| step.due),
            self.queued.front().map(|intent| intent.expires),
            self.background_step.as_ref().map(|(_, due, _)| *due),
            self.agent_step.as_ref().map(|step| step.due),
            self.run_view.due(),
            self.agent_send.as_ref().map(agent_send::Step::due),
            self.rewind.as_ref().and_then(|r| r.due),
        ];
        candidates.into_iter().flatten().min()
    }
}

/// The screen's menu for `subject`, with the question's "Type something" and "Chat about this"
/// rows. `typing` is the entry whose text may differ because an answer is being typed on it.
fn read(
    subject: &Subject,
    screen: &Screen,
    typing: Option<usize>,
) -> Option<(screens::Menu, Option<usize>, Option<usize>)> {
    match subject {
        Subject::Question(question) => question_menu(screen, question, typing.is_some()),
        Subject::FormQuestion { questions, at } => {
            form_question(screen, questions, *at).map(|shown| (shown.menu, shown.other, shown.chat))
        }
        Subject::Form(_) => None,
        Subject::Tool { needles, choices } => {
            let prompt = screens::permission(screen)?;
            let texts = prompt.menu.texts();
            let same = texts.len() == choices.len()
                && texts.iter().zip(choices).enumerate().all(|(i, (a, b))| a == b || typing == Some(i));
            (same && names(&prompt, needles)).then_some((prompt.menu, None, None))
        }
        Subject::Plan { choices } => {
            let menu = screens::plan(screen)?;
            let texts = menu.texts();
            let same = texts.len() == choices.len()
                && texts.iter().zip(choices).enumerate().all(|(i, (a, b))| a == b || typing == Some(i));
            same.then_some((menu, None, None))
        }
        Subject::Menu { header, title, choices } => {
            let panel = menu_panel(screen)?;
            let menu = panel.menu?;
            let texts = menu.texts();
            let same = texts.len() == choices.len()
                && texts.iter().zip(choices).enumerate().all(|(i, (a, b))| a == b || typing == Some(i));
            (panel.header == *header && panel.title == *title && same).then_some((menu, None, None))
        }
        Subject::ScreenForm(want) => {
            let panel = menu_panel(screen)?;
            let mut shown = shown_menu(&panel);
            if let Some((at, boxed)) = want.other.filter(|(other, _)| typing == Some(*other)) {
                *shown.choices.get_mut(at)? = want.choices.get(at)?.clone();
                *shown.notes.get_mut(at)? = want.notes.get(at)?.clone();
                shown.other = want.other;
                // Typing into the multi-select's own row can also mark its current tab answered.
                // No other tab or choice may change, and the typed row still needs its own tick.
                if boxed
                    && let (Some(before), Some(after)) = (&want.form, &mut shown.form)
                    && let Some(current) = before.current.filter(|&i| after.current == Some(i))
                    && let (Some((_, was_answered)), Some((_, answered))) =
                        (before.questions.get(current), after.questions.get_mut(current))
                    && *answered
                {
                    *answered = *was_answered;
                }
            }
            (shown == **want).then_some((panel.menu?, None, None))
        }
        Subject::Panel { rows } => {
            let panel = menu_panel(screen)?;
            let empty = screens::Menu { entries: Vec::new(), lines: Vec::new(), footer: 0 };
            (panel.menu.is_none() && panel.rows == *rows).then_some((empty, None, None))
        }
        Subject::Prompt(want) | Subject::HandoverRead { shown: want, .. } => {
            prompt::still_shown(want, screen).map(|menu| (menu, None, None))
        }
        Subject::Blocked { entries } => blocked::still_shown(entries, screen).map(|menu| (menu, None, None)),
    }
}

/// Entry `i` of the menu reads exactly `text`, the rows it wraps onto included, in its ticked box
/// when it has one.
fn entry_shows(menu: &screens::Menu, i: usize, text: &str) -> bool {
    let Some(entry) = menu.entries.get(i) else { return false };
    let end = menu.entries.get(i + 1).map_or(menu.footer, |e| e.row);
    let shown = collapse(&format!("{} {}", entry.text, screens::rows_between(menu, entry.row + 1, end)));
    let shown = match screens::checkbox(&shown) {
        Some((true, rest)) => rest,
        Some((false, _)) => return false,
        None => shown.as_str(),
    };
    squash(shown) == squash(text)
}

fn names(prompt: &screens::Permission, needles: &[Needle]) -> bool {
    let text = collapse(&format!("{} {}", prompt.body.join(" "), prompt.question));
    !needles.is_empty()
        && needles.iter().all(|n| match n {
            Needle::Rows(want) => has_rows(&prompt.body, want),
            Needle::Word(forms) => forms.iter().any(|f| has_word(&text, &collapse(f))),
        })
}

fn label_matches(text: &str, label: &str) -> bool {
    let after = |long: &str, short: &str| long.strip_prefix(short).is_some_and(|rest| rest.starts_with(' '));
    // The label alone, the label with its description on the same row, or a long label wrapped
    // at a space (its first row only).
    text == label || after(text, label) || text.chars().count() >= 12 && after(label, text)
}

/// Whether a choice's row and the rows under it say `option` and nothing else: its label, alone or
/// with its description. One label can be the start of another, which `label_matches` lets pass.
fn whole_choice(row: &str, note: &str, option: &claude_switch_core::transcript::QuestionOption) -> bool {
    let shown = squash(row) + &squash(note);
    let label = squash(&option.label);
    let whole = format!("{label}{}", squash(&option.description));
    // Cut by the screen, but not within the label.
    let cut = |rest: &str| rest.len() > label.len() && whole.starts_with(rest);
    shown == whole || note.is_empty() && shown == label || shown.strip_suffix('…').is_some_and(cut)
}

fn question_menu(
    screen: &Screen,
    question: &Question,
    typed: bool,
) -> Option<(screens::Menu, Option<usize>, Option<usize>)> {
    if crate::attention::screen_permission_prompt(screen) {
        return None;
    }
    // Without the preview box beside the choices, which is the option's, never the question's.
    let view = screens::question_view(screen);
    let screen = &*view;
    let menu = screens::menu(screen)?;
    let options = question.options.len();
    if menu.entries.len() < options
        || !menu.entries.iter().zip(&question.options).all(|(e, o)| label_matches(&e.text, &collapse(&o.label)))
    {
        return None;
    }
    let (mut other, mut chat) = (None, None);
    for (i, entry) in menu.entries.iter().enumerate().skip(options) {
        if entry.text.starts_with(screens::CHAT_ABOUT) && chat.is_none() {
            chat = Some(i);
        } else if other.is_none() && chat.is_none() && (typed || entry.text.starts_with(screens::OTHER)) {
            other = Some(i);
        } else {
            return None;
        }
    }
    collapse(&menu.above(15).join(" ")).contains(&collapse(&question.question)).then_some((menu, other, chat))
}

/// One question of a form as the screen shows it. The menu's entries are the rows in the order the
/// arrow keys walk them: a multi-select's unnumbered Submit or Next row is an entry of its own,
/// after "Type something".
#[derive(Clone, Debug)]
struct FormShown {
    menu: screens::Menu,
    /// The "Type something" row; `None` on a page without one (a question whose options have
    /// previews, Claude Code 2.1.332).
    other: Option<usize>,
    submit: Option<usize>,
    /// "Chat about this", the last row; Claude Code 2.1.340 has none.
    chat: Option<usize>,
    /// The options' boxes (multi-select only), in order.
    marks: Vec<bool>,
    /// The "Type something" row with its box, the rows it wraps onto joined.
    typed: String,
}

/// Question `at` of the form, only as its own screen: a menu footer; right above the entries,
/// the tab row naming the form's questions in order, then this question's text and nothing
/// else; every option in order (with its box for a multi-select), then "Type something", the
/// multi-select's Submit or Next row, and "Chat about this" (up to Claude Code 2.1.339).
fn form_question(screen: &Screen, questions: &[Question], at: usize) -> Option<FormShown> {
    if crate::attention::screen_permission_prompt(screen) {
        return None;
    }
    let question = questions.get(at)?;
    let view = screens::question_view(screen);
    let screen = &*view;
    let mut menu = screens::menu(screen)?;
    let n = question.options.len();
    let multi = question.multi_select;
    // Up to Claude Code 2.1.339 "Chat about this" is the last entry; a single choice whose options
    // have previews then has no "Type something" row, and "Chat about this" follows the options.
    // From 2.1.340 there is no "Chat about this", and "Type something else" always follows.
    // Only the 2.1.340 tab row ("Ask Fruits ✔ Size Submit") goes without "Chat about this": under
    // it a last row starting with those words is text typed into "Type something else".
    let above = menu.above_box(FORM_ROWS);
    let (tabs, asks) = above.split_first()?;
    let ask_tabs = screens::ask_tab_row(tabs);
    let has_chat = !ask_tabs && menu.entries.last().is_some_and(|e| e.text.starts_with(screens::CHAT_ABOUT));
    let bare = has_chat && !multi && menu.entries.len() == n + 1 && menu.entries[n].text == screens::CHAT_ABOUT;
    (menu.entries.len() == n + 1 + usize::from(has_chat) || bare).then_some(())?;
    (screens::tab_bar(tabs) && squash(&asks.join(" ")) == squash(&question.question)).then_some(())?;
    (has_chat || ask_tabs).then_some(())?;
    let tabs = squash(tabs);
    let mut from = 0;
    for header in questions.iter().map(|q| squash(&q.header)).filter(|h| !h.is_empty()) {
        from += tabs.get(from..)?.find(&header)? + header.len();
    }
    let mut marks = Vec::new();
    for (entry, option) in menu.entries.iter().zip(&question.options) {
        let label = if multi {
            let (on, label) = screens::checkbox(&entry.text)?;
            marks.push(on);
            label
        } else {
            entry.text.as_str()
        };
        label_matches(label, &collapse(&option.label)).then_some(())?;
    }
    if bare {
        return Some(FormShown { menu, other: None, submit: None, chat: Some(n), marks, typed: String::new() });
    }
    let submit = if multi { Some(screens::submit_row(screen, &menu, n)?) } else { None };
    let other = &menu.entries[n];
    let end = submit.as_ref().map_or_else(|| menu.entries.get(n + 1).map_or(menu.footer, |e| e.row), |s| s.row);
    let typed = collapse(&format!("{} {}", other.text, screens::rows_between(&menu, other.row + 1, end)));
    let fits = if multi { screens::checkbox(&typed).is_some() } else { !typed.starts_with('[') };
    fits.then_some(())?;
    if let Some(submit) = submit {
        menu.entries.insert(n + 1, submit);
    }
    let chat = has_chat.then(|| menu.entries.len() - 1);
    Some(FormShown { menu, other: Some(n), submit: multi.then_some(n + 1), chat, marks, typed })
}

/// The "Type something" row as it opens, holding no text.
fn pristine(multi: bool, row: &str) -> bool {
    if multi {
        row == screens::OTHER_BOX || row == screens::OTHER_BOX_ELSE
    } else {
        row == format!("{}.", screens::OTHER) || row == screens::OTHER_ELSE
    }
}

/// The "Type something" row shows `text`: in its ticked box (multi-select), or in place of the
/// row's own words (the single-choice rendering is not recorded yet, so only that it is there).
fn typed_shows(multi: bool, row: &str, text: &str) -> bool {
    if multi {
        [squash(&format!("[✔] {text}")), squash(&format!("[√] {text}"))].contains(&squash(row))
    } else {
        !pristine(false, row) && squash(row).contains(&squash(text))
    }
}

/// The answers the card holds, checked: every question answered, a single choice by one choice
/// or a text, texts short, without control characters and not starting with a digit. `Err`
/// names the first offending question and why.
fn form_answers(questions: &[Question], picks: &Picks) -> Result<Vec<Answer>, (usize, &'static str)> {
    questions
        .iter()
        .enumerate()
        .map(|(k, question)| {
            if picks.needs_review.get(k).copied().unwrap_or(false) {
                return Err((k, RECHECK_ANSWER));
            }
            let raw = picks.fields.get(k).map_or("", TextField::text);
            let text = collapse(raw);
            let text = match text {
                _ if text.is_empty() => None,
                _ if text.chars().count() > MAX_TEXT || text.chars().any(char::is_control) => {
                    return Err((k, BAD_TEXT));
                }
                // Digits pick choices in the CLI's menus.
                _ if text.starts_with(|c: char| c.is_ascii_digit()) => return Err((k, DIGIT_FIRST)),
                text => Some(text),
            };
            let chosen = picks.chosen.get(k).map_or(&[][..], Vec::as_slice);
            let picks: Vec<usize> = chosen.iter().enumerate().filter(|(_, on)| **on).map(|(i, _)| i).collect();
            match (question.multi_select, picks.len(), &text) {
                (_, 0, None) => Err((k, UNANSWERED)),
                (false, n, text) if n > 1 || n == 1 && text.is_some() => Err((k, BOTH)),
                _ => Ok(Answer { picks, text }),
            }
        })
        .collect()
}

/// Marks every unanswered question (plus `bad_qi`) in `picks.missing` so validation highlights all
/// incomplete questions at once.
fn mark_form_missing(questions: &[Question], picks: &mut Picks, bad_qi: usize) {
    picks.missing.resize(questions.len(), false);
    for (k, q) in questions.iter().enumerate() {
        let has_pick = picks.chosen.get(k).is_some_and(|r| r.iter().any(|&on| on));
        let has_text = picks.fields.get(k).is_some_and(|f| !collapse(f.text()).is_empty());
        let needs_review = picks.needs_review.get(k).copied().unwrap_or(false);
        picks.missing[k] =
            k == bad_qi || needs_review || (!has_pick && !has_text) || (!q.multi_select && has_pick && has_text);
    }
}

/// A question's answer as the review writes it: the chosen labels in order, then the text.
fn answer_line(question: &Question, answer: &Answer) -> String {
    let mut parts: Vec<String> = answer.picks.iter().map(|&i| collapse(&question.options[i].label)).collect();
    parts.extend(answer.text.clone());
    parts.join(", ")
}

/// The next key of a form, from a screen that must show what the last key should have led to:
/// the key, what it should lead to, and what to say if it does not. `Err` (with why) while the
/// screen does not show the expected state, or shows something the run must not go past.
fn form_next(run: &FormRun, screen: &Screen) -> Result<(Vec<u8>, Expect, &'static str), &'static str> {
    let at = match &run.expect {
        Expect::Review(want) => {
            let review = screens::review(screen).filter(|r| want.is_none() || r.highlight == *want).ok_or(run.why)?;
            return review_next(run, &review, screen);
        }
        Expect::Submitted => return Err(NOT_CLOSED),
        Expect::Opened(at) | Expect::Shows { at, .. } | Expect::Typed { at, .. } => *at,
    };
    let shown = form_question(screen, &run.questions, at).ok_or(run.why)?;
    let cursor = shown.menu.highlight().ok_or(run.why)?;
    let multi = run.questions[at].multi_select;
    let met = match &run.expect {
        Expect::Shows { cursor: c, marks, other, .. } => cursor == *c && shown.marks == *marks && shown.typed == *other,
        Expect::Typed { cursor: c, marks, text, .. } => {
            cursor == *c && shown.marks == *marks && typed_shows(multi, &shown.typed, text)
        }
        _ => true,
    };
    if !met {
        return Err(run.why);
    }
    question_next(run, at, &shown, cursor, screen)
}

/// The next key on question `at`: tick or clear each box that differs from the answer, type the
/// text, then choose the answer (or the Submit or Next row), which leads to the next question or
/// the review.
fn question_next(
    run: &FormRun,
    at: usize,
    shown: &FormShown,
    cursor: usize,
    screen: &Screen,
) -> Result<(Vec<u8>, Expect, &'static str), &'static str> {
    let answer = &run.answers[at];
    let multi = run.questions[at].multi_select;
    let to = |target: usize| {
        let expect = Expect::Shows { at, cursor: target, marks: shown.marks.clone(), other: shown.typed.clone() };
        (moves(cursor, target, screen), expect, NOT_MOVED)
    };
    if multi {
        for (j, &on) in shown.marks.iter().enumerate() {
            if on != answer.picks.contains(&j) {
                if cursor != j {
                    return Ok(to(j));
                }
                let mut marks = shown.marks.clone();
                marks[j] = !on;
                return Ok((
                    b"\r".to_vec(),
                    Expect::Shows { at, cursor, marks, other: shown.typed.clone() },
                    NOT_TICKED,
                ));
            }
        }
    }
    match (&answer.text, shown.other) {
        // A page without "Type something" takes no typed answer.
        (Some(_), None) => return Err(NO_FIELD),
        (None, None) => {}
        (Some(text), Some(_)) if typed_shows(multi, &shown.typed, text) => {}
        (Some(text), Some(other)) if pristine(multi, &shown.typed) => {
            if cursor != other {
                return Ok(to(other));
            }
            let expect = Expect::Typed { at, cursor, marks: shown.marks.clone(), text: text.clone() };
            return Ok((text.as_bytes().to_vec(), expect, NOT_TYPED));
        }
        (None, Some(_)) if pristine(multi, &shown.typed) => {}
        _ => return Err(OTHER_TAKEN),
    }
    let target = match (multi, answer.picks.first()) {
        (true, _) => shown.submit.ok_or(CHANGED)?,
        (false, Some(&i)) => i,
        (false, None) => shown.other.ok_or(NO_FIELD)?,
    };
    if cursor != target {
        return Ok(to(target));
    }
    let (expect, why) = if at + 1 < run.questions.len() {
        (Expect::Opened(at + 1), NO_NEXT)
    } else {
        (Expect::Review(None), NO_REVIEW)
    };
    Ok((b"\r".to_vec(), expect, why))
}

/// On the review: Enter on "Submit answers" once every row reads the question and the answer
/// the card holds.
fn review_next(
    run: &FormRun,
    review: &screens::Review,
    screen: &Screen,
) -> Result<(Vec<u8>, Expect, &'static str), &'static str> {
    let same = review.answers.len() == run.questions.len()
        && review.answers.iter().zip(run.questions.iter().zip(&run.answers)).all(|((q, a), (question, answer))| {
            // Claude Code 2.1.340 names each question by its header.
            (squash(q) == squash(&question.question)
                || !question.header.is_empty() && squash(q) == squash(&question.header))
                && squash(a) == squash(&answer_line(question, answer))
        });
    if !same {
        return Err(REVIEW_DIFFERS);
    }
    match review.highlight {
        Some(0) => Ok((b"\r".to_vec(), Expect::Submitted, NOT_CLOSED)),
        Some(h) => Ok((moves(h, 0, screen), Expect::Review(Some(0)), NOT_MOVED)),
        None => Err(CHANGED),
    }
}

#[cfg(test)]
fn shown(screen: &Screen, question: &Question) -> Option<screens::Menu> {
    question_menu(screen, question, false).map(|(menu, ..)| menu)
}

/// The arrow keys that move the menu's highlight from `from` to `to`.
fn moves(from: usize, to: usize, screen: &Screen) -> Vec<u8> {
    let key = if to > from { mdshared_term::Key::Down } else { mdshared_term::Key::Up };
    let one = mdshared_term::input::encode_key(key, mdshared_term::Mods::NONE, &screen.modes());
    one.repeat(from.abs_diff(to))
}

fn answer_text(field: &TextField) -> Result<String, &'static str> {
    let text = collapse(field.text());
    if text.is_empty() || text.chars().count() > MAX_TEXT || text.chars().any(char::is_control) {
        return Err(BAD_TEXT);
    }
    Ok(text)
}

fn write(tab: &mut Tab, bytes: &[u8]) -> Result<(), &'static str> {
    if screens::blocked_dialog(&tab.term.screen) {
        return Err(CHANGED);
    }
    if bytes == ESC && screens::esc_may_apply_marks(&tab.term.screen) {
        return Err(ESC_MARKS);
    }
    // Enter or a choice on the list would mark a call: only its own card sends keys there.
    if screens::blocked_footer_shown(&tab.term.screen) {
        return Err(FOOTER_KEYS);
    }
    write_key(tab, bytes)
}

/// A key into a panel Chat drives itself (the `/effort` panel's arrows, `s` and Esc), with the
/// same checks as a card's keys.
pub(in crate::view::chat) fn panel_key(tab: &mut Tab, bytes: &[u8]) -> Result<(), &'static str> {
    write(tab, bytes)
}

fn write_for(tab: &mut Tab, subject: &Subject, bytes: &[u8]) -> Result<(), &'static str> {
    if matches!(subject, Subject::Blocked { .. }) { write_key(tab, bytes) } else { write(tab, bytes) }
}

fn write_key(tab: &mut Tab, bytes: &[u8]) -> Result<(), &'static str> {
    if tab.term.screen.modes().alt_screen {
        return Err(CHANGED);
    }
    let chat = &mut tab.pane.as_mut().expect("Chat pane").chat;
    #[cfg(test)]
    chat.writes.push(bytes.to_vec());
    if !chat.demo && !chat.scripted() {
        let pty =
            tab.term.pty.as_ref().filter(|p| tab.term.ended.is_none() && p.running()).ok_or("The session ended.")?;
        pty.write(bytes).map_err(|_| "The terminal write failed. Check the terminal.")?;
    }
    tab.term.scroll = 0;
    tab.term.selection = None;
    Ok(())
}

fn tool_prompt(kind: &ItemKind, alone: bool, cwd: &Path, screen: &Screen) -> Option<Shown> {
    if is_plan(kind) {
        // Only the plan's own menu: the plan itself is in the conversation, from the transcript.
        let menu = screens::plan(screen)?;
        let amend = menu.footer_text().contains(screens::AMEND);
        return Some(Shown {
            matched: alone,
            question: screens::PLAN_ASKS.to_owned(),
            body: Vec::new(),
            choices: menu.texts(),
            deny: screens::plan_keep(&menu),
            amend,
        });
    }
    let prompt = screens::permission(screen)?;
    let needles = needles(kind, cwd);
    let deny = prompt.menu.entries.iter().rposition(|e| e.text.starts_with("No"));
    let amend = prompt.menu.footer_text().contains(screens::AMEND);
    Some(Shown {
        matched: alone && names(&prompt, &needles),
        question: prompt.question,
        body: prompt.body,
        choices: prompt.menu.texts(),
        deny: if amend { deny } else { prompt.tell },
        amend,
    })
}

impl Chat {
    /// Terminal input, Cancel, or a switch away from Chat: every card key sequence in flight
    /// stops before its next key and says so, instead of going on later from a screen it no
    /// longer knows. True when one did.
    ///
    /// Only an answer stopped before its Enter marks its prompt as one to answer in the terminal:
    /// the user is answering it there. An answer whose Enter went was sent, so it ends quietly (its
    /// text still goes to the composer). A rewind keeps its own notice on its card; a Ctrl+B or a
    /// Stop agent leaves a notice only, which goes when the card shows something else, so a later
    /// prompt for the pending call is still answered from the card.
    pub(in crate::view::chat) fn interrupt_card(&mut self) -> bool {
        let card = &mut self.question;
        let queued = !card.queued.is_empty();
        card.queued.clear();
        let rewind = card.rewind.as_mut().filter(|r| r.in_flight()).map(|r| r.interrupt(INTERRUPTED)).is_some();
        let side = card.background_step.take().is_some() | card.agent_step.take().is_some() | card.run_view.stop();
        if side || queued {
            card.error = Some(INTERRUPTED);
        }
        // A message on its way to an agent stays in the box, which says why it stopped.
        let to_agent = card.agent_send.take().is_some();
        if to_agent {
            self.error = Some(agent_send::INTERRUPTED_SEND);
        }
        let answer = match self.question.step.take() {
            // Enter already went: the step stays and keeps the card from taking a second click
            // until the prompt closes or its wait runs out, as it does without an interruption.
            Some(step) if step.stage == Stage::Sent => {
                self.question.step = Some(step);
                false
            }
            Some(step) => {
                self.question.step = Some(step);
                self.question_failed(INTERRUPTED);
                true
            }
            None => false,
        };
        rewind || side || queued || to_agent || answer
    }

    pub(super) fn question_failed(&mut self, error: &'static str) {
        self.question.queued.clear();
        if let Some(step) = self.question.step.take()
            && step.stage == Stage::Sent
        {
            // Enter went: the text is kept for the composer all the same.
            self.hold(&step);
        }
        self.question.error = Some(error);
        self.question.failed = true;
        self.question.answerable = None;
        if self.question.blocked_live {
            // Unlike a permission prompt, this dialog can apply approvals on Esc. A stale
            // card action failing here must not hand the keyboard to the CLI on its own.
            return;
        }
        // The question is Claude's: the drawer shows its terminal, not a shell.
        self.drawer_back_to_claude();
        if self.drawer == Drawer::Closed {
            self.drawer = Drawer::Manual;
        }
        // The question is the terminal's now: the answer is typed there, unless the keyboard is
        // in use here.
        if !self.keeps_keyboard(Instant::now()) {
            self.drawer_focus = true;
        }
    }

    /// Keeps the text of an answer meant for the composer until it lands there.
    fn hold(&mut self, step: &Step) {
        let Then::Chat(text) = &step.then else { return };
        if text.is_empty() {
            return;
        }
        if collapse(self.question.field.text()) == *text {
            self.question.field.clear();
        }
        for field in &mut self.question.form.fields {
            if collapse(field.text()) == *text {
                field.clear();
            }
        }
        self.hold_text(text.clone());
    }

    /// Text for the message box joins what already waits for it there, never replacing it (the
    /// same text twice is kept once), and lands once the box is empty.
    fn hold_text(&mut self, text: String) {
        match &mut self.question.held {
            Some(held) if *held == text || held.ends_with(&format!("\n\n{text}")) => {}
            Some(held) => {
                held.push_str("\n\n");
                held.push_str(&text);
            }
            None => self.question.held = Some(text),
        }
        self.land_held();
    }

    /// Drops a click's "other keys are on their way" notice once they have gone.
    fn clear_busy(&mut self) -> bool {
        // A queued draft is no key on its way: the card answers ahead of it.
        let Some(busy) = self.question.busy.filter(|_| self.waiting().is_none() && !self.enter_only()) else {
            return false;
        };
        self.question.busy = None;
        self.question.error.take_if(|error| *error == busy).is_some()
    }

    /// Puts the held text in the composer once it is empty and nothing is being sent.
    fn land_held(&mut self) -> bool {
        if self.question.held.is_none() || self.has_draft() || self.locked() {
            return false;
        }
        self.editor.set(self.question.held.take().unwrap_or_default());
        true
    }

    /// Follows the transcript's pending call and the screen's prompt; true when the card changed.
    pub(super) fn sync_question(&mut self, model: &Model, cwd: &Path, screen: &Screen) -> bool {
        let blocked_dialog = screens::blocked_dialog(screen);
        let pending = pending(model);
        let item = pending.as_ref().map(|p| p.item);
        let mut changed = false;
        if self.question.item != item {
            // What was typed answers the call it was typed for, never the next one. A question read
            // from the screen first is the same one when its call follows in the transcript.
            let same_question = self.question.item.is_none()
                && self.question.menu.as_ref().is_none_or(|menu| {
                    matches!(pending.as_ref().map(|p| p.kind), Some(Kind::Question(Some(questions)))
                        if menu.asks(questions))
                });
            let step = self.question.step.take();
            if let Some(step) = step.as_ref().filter(|step| step.stage == Stage::Sent) {
                // "Chat about this" and "No, and tell Claude" return to the prompt; the text
                // goes as the next message.
                self.hold(step);
            }
            // A screen-driven step keeps its own subject. Each key still needs the same screen,
            // and handover approval also rechecks the transcript before Enter.
            let step = step.filter(|step| {
                matches!(
                    step.subject,
                    Subject::Prompt(_)
                        | Subject::HandoverRead { .. }
                        | Subject::Blocked { .. }
                        | Subject::ScreenForm(_)
                )
            });
            let prompt = self.question.prompt.take();
            let prompt_view = std::mem::take(&mut self.question.prompt_view);
            let blocked = self.question.blocked.take();
            let blocked_view = std::mem::take(&mut self.question.blocked_view);
            let denials = std::mem::take(&mut self.question.denials);
            let denials_watch = std::mem::take(&mut self.question.denials_watch);
            let field = std::mem::take(&mut self.question.field);
            let held = self.question.held.take();
            let agent_step = self.question.agent_step.take();
            let agent_send = self.question.agent_send.take();
            let cli_agent = self.question.cli_agent.take();
            let rewind = self.question.rewind.take();
            let painted_form = self.question.painted_form.take();
            let error = self.question.error.filter(|_| agent_step.is_some() || step.is_some());
            let card_gen = self.question.card_gen;
            let appearance_gen = self.question.appearance_gen;
            let painted_gen = self.question.painted_gen;
            let card_key = std::mem::take(&mut self.question.card_key);
            self.question = Card {
                revision: self.question.revision,
                painted_revision: self.question.painted_revision,
                card_gen,
                appearance_gen,
                painted_gen,
                card_key,
                item,
                field,
                held,
                agent_step,
                agent_send,
                cli_agent,
                rewind,
                painted_form,
                error,
                step,
                sending_at: self.question.sending_at,
                prompt,
                prompt_view,
                blocked,
                blocked_view,
                denials,
                denials_watch,
                ..Card::default()
            };
            if !same_question {
                self.question.field.clear();
            }
            changed = true;
        }
        changed |= std::mem::replace(&mut self.question.blocked_live, blocked_dialog) != blocked_dialog;
        let shown = match pending.as_ref().map(|p| p.kind) {
            Some(Kind::Tool(kind)) if !self.menus_off && !blocked_dialog => {
                tool_prompt(kind, pending.as_ref().is_some_and(|p| p.alone), cwd, screen)
            }
            _ => None,
        };
        // A recognised prompt that card does not answer (no pending call, several, a subagent's,
        // or a prompt that does not name the call) is read from the screen alone. The plan's own
        // menu is no such prompt.
        let covered = shown.as_ref().is_some_and(|s| s.matched)
            || matches!(pending.as_ref().map(|p| p.kind), Some(Kind::Tool(kind)) if is_plan(kind) && shown.is_some());
        let prompt = (!self.menus_off && !covered && !blocked_dialog).then(|| prompt::shown(screen)).flatten();
        let shown = if prompt.is_some() { None } else { shown };
        if self.question.prompt != prompt {
            self.question.prompt_view = prompt::View::default();
            self.question.prompt = prompt;
            self.question.well_scroll = 0.0;
            self.question.well_expanded = false;
            self.question.well_rect = None;
            self.question.well_over = 0.0;
            changed = true;
        }
        if self.question.shown != shown {
            self.question.well_scroll = 0.0;
            self.question.well_expanded = false;
            self.question.well_rect = None;
            self.question.well_over = 0.0;
            changed = true;
        }
        self.question.approval = shown.is_some();
        let answerable = pending.as_ref().filter(|_| !self.question.failed).filter(|p| match p.kind {
            Kind::Question(questions) => questions.is_some_and(answerable),
            Kind::Tool(_) => shown.as_ref().is_some_and(|s| s.matched),
        });
        let answerable = answerable.map(|p| p.item.offset);
        // Which of the form's questions the terminal shows: the card marks its tab.
        let form_shown = match pending.as_ref().map(|p| p.kind) {
            Some(Kind::Question(Some(questions))) if form(questions) => (0..questions.len())
                .find(|&at| form_question(screen, questions, at).is_some())
                .or_else(|| screens::review(screen).map(|_| questions.len())),
            _ => None,
        };
        changed |= std::mem::replace(&mut self.question.form_shown, form_shown) != form_shown;
        let no_chat_about = match pending.as_ref().map(|p| p.kind) {
            Some(Kind::Question(Some(questions))) if form(questions) => form_shown
                .and_then(|at| form_question(screen, questions, at))
                .is_some_and(|shown| shown.chat.is_none() && shown.other.is_some()),
            Some(Kind::Question(Some([question]))) => {
                question_menu(screen, question, true).is_some_and(|(_, other, chat)| chat.is_none() && other.is_some())
            }
            _ => false,
        };
        changed |= std::mem::replace(&mut self.question.no_chat_about, no_chat_about) != no_chat_about;
        // A rewind that stopped and left its screen open keeps its card (its reason and that the
        // screen is still open) while that screen shows, and goes once it is gone.
        let rewind_screen = screens::rewind_list(screen).is_some() || screens::rewind_actions(screen).is_some();
        let left_open = self.question.rewind.as_ref().is_some_and(|r| r.failed() && r.note == Some(rewind::LEFT_OPEN));
        if left_open && !rewind_screen {
            self.question.rewind = None;
            changed = true;
        }
        let rewind_holds = self.question.rewind.as_ref().is_some_and(|r| !r.failed() || (left_open && rewind_screen));
        // Any other menu the screen shows, unless a question or prompt card already covers it.
        // A Stop agent or a rewind drives the CLI's list itself; so does a stopped one left open.
        let free = !self.menus_off
            && !(self.effort_step.is_some() && screens::effort_panel_shown(screen))
            && shown.is_none()
            && self.question.agent_step.is_none()
            && !rewind_holds
            && !matches!(pending.as_ref().map(|p| p.kind), Some(Kind::Question(_)));
        // Claude Code's list of blocked calls has a card of its own: its rows are no plain choices.
        let blocked = (!self.menus_off && blocked_dialog).then(|| blocked::shown(screen)).flatten();
        if self.question.blocked != blocked {
            self.question.blocked_view = blocked::View::default();
            self.question.blocked = blocked;
            changed = true;
        }
        let menu = ((free || !self.menus_off && blocked_dialog) && self.question.blocked.is_none())
            .then(|| menu_shown(screen))
            .flatten();
        // A click can straddle the echo of the previous click. Its coordinates
        // and the values painted optimistically are still current in that case.
        let menu_changed = self.question.menu != menu;
        let tick_ack = match (&self.question.step, &self.question.menu, &menu) {
            (Some(step), Some(old), Some(new)) if menu_changed && step.epoch != self.output_epoch => {
                new.confirms_toggle(step) && old.card_key() == new.card_key()
            }
            _ => false,
        };
        changed |= menu_changed && !tick_ack;
        if tick_ack && self.question.painted_form == self.question.menu {
            self.question.painted_form = menu.clone();
        }
        let covered =
            shown.is_some() || menu.is_some() || self.question.prompt.is_some() || self.question.blocked.is_some();
        let background = pending.as_ref().filter(|_| !covered).and_then(|p| background::shell_offer(Some(p), screen));
        let background_changed = self.question.background != background;
        changed |= background_changed;
        self.question.background = background;
        let question = matches!(pending.as_ref().map(|p| p.kind), Some(Kind::Question(_)));
        let agents = if covered || question { Vec::new() } else { background::agent_offers(model, screen) };
        let other = menu_changed || self.question.agents != agents;
        changed |= self.question.agents != agents;
        self.question.agents = agents;
        self.question.menu = menu;
        let run_anyway = if covered || question || self.menus_off { None } else { run_anyway::shown(model, screen) };
        if self.question.run_anyway != run_anyway {
            self.question.run_view.changed();
            self.question.run_anyway = run_anyway;
            changed = true;
        }
        // An interruption's notice is about the card that was shown: not the next one's status.
        if (other || background_changed) && !self.question.failed && self.question.error == Some(INTERRUPTED) {
            self.question.error = None;
            changed = true;
        }
        // Only a question or permission card has a field: no hidden card keeps the keyboard.
        let typed = self.question.menu.as_ref().is_some_and(|menu| menu.other.is_some());
        let field = matches!(pending.as_ref().map(|p| p.kind), Some(Kind::Question(_))) || shown.is_some() || typed;
        let field = field && self.question.prompt.is_none();
        if !field && std::mem::take(&mut self.question.focus) {
            changed = true;
        }
        // A screen question's own answer goes with it.
        if self.question.item.is_none() && self.question.menu.is_none() && self.question.step.is_none() {
            self.question.field.clear();
        }
        self.question.shown = shown;
        let next_key = if rewind_shown(&self.question, model) {
            CardKey::Rewind(self.question.rewind.as_ref().is_some_and(|r| r.choosing()))
        } else if let Some(p) = &self.question.prompt {
            CardKey::Prompt(p.clone())
        } else if let Some(b) = &self.question.blocked {
            CardKey::Blocked { entries: b.entries.clone(), detail: b.detail.clone() }
        } else if let Some(item) = self.question.item
            && (self.question.shown.is_some() || matches!(pending.as_ref().map(|p| p.kind), Some(Kind::Question(_))))
        {
            CardKey::Item { generation: model.chat.generation, item, shown: self.question.shown.clone() }
        } else if let Some(menu) = &self.question.menu {
            CardKey::Menu(Box::new(menu.card_key()))
        } else {
            CardKey::None
        };
        self.question.sync_card_key(next_key);
        changed |= self.question.sync_denials(denials::current(model));
        changed |= std::mem::replace(&mut self.question.answerable, answerable) != answerable;
        if changed {
            self.question.revision = self.question.revision.wrapping_add(1);
        }
        changed | tick_ack | self.clear_busy() | self.land_held()
    }

    /// The working line's words while the card shows a CLI menu with choices: the CLI waits for
    /// the user, whatever the transcript says.
    pub(in crate::view) fn menu_waiting(&self) -> Option<&'static str> {
        self.question.menu.as_ref().filter(|menu| !menu.panel()).map(|_| ASKING)
    }

    pub(super) fn question_notice(&self) -> Option<&'static str> {
        let card = &self.question;
        let rewind = card.rewind.as_ref().is_some_and(rewind::Rewind::in_flight);
        (card.step.is_some()
            || card.background_step.is_some()
            || card.agent_step.is_some()
            || card.run_view.sending()
            || card.agent_send.is_some()
            || rewind)
            .then_some(WAITING)
    }

    /// The composer's notice while a card's text waits for it.
    pub(super) fn held_notice(&self) -> Option<&'static str> {
        self.question.held.as_ref().map(|_| HELD)
    }
}

fn ready(tab: &Tab) -> bool {
    let pane = tab.pane.as_ref().expect("Chat pane");
    !pane.chat.identity_unverified
        && pane.model.error.is_none()
        && tab.term.ended.is_none()
        && (pane.chat.demo || pane.chat.scripted() || tab.term.running())
}

/// The transcript must identify the lone pending call as a Read of the exact saved file.
fn handover_call(model: &Model, saved: &Path) -> Option<ItemId> {
    let call = pending(model)?;
    let Kind::Tool(ItemKind::Tool { name, file_path: Some(path), .. }) = call.kind else { return None };
    (call.alone && name == "Read" && prompt::same_read_path(path, saved)).then_some(call.item)
}

/// `answered`: the Read of it that has its answer already.
pub(super) fn handover_read_blocker(
    model: &Model,
    screen: &Screen,
    saved: &Path,
    answered: Option<ItemId>,
) -> Option<&'static str> {
    match handover_call(model, saved) {
        None => return Some("the transcript did not show a lone pending Read of the handover file"),
        call if call == answered => return Some("this Read was answered"),
        Some(_) => {}
    }
    prompt::handover_read(screen, saved)
        .is_none()
        .then_some("the terminal did not show the complete permission prompt for the exact file")
}

/// The in-place handover authorizes only Reads of its saved file, each once. Use the same
/// row-for-row subject and checked highlight/Enter as a permission card.
pub(super) fn approve_handover_read(tab: &mut Tab, now: Instant, saved: &Path) -> bool {
    let Some(pane) = tab.pane.as_ref() else { return false };
    if !ready(tab) || pane.chat.waiting().is_some() || pane.chat.enter_only() || pane.chat.question.step.is_some() {
        return false;
    }
    let Some(call) = handover_call(&pane.model, saved) else { return false };
    let Some((shown, target)) = prompt::handover_read(&tab.term.screen, saved) else { return false };
    let Some(from) = prompt::still_shown(&shown, &tab.term.screen).and_then(|menu| menu.highlight()) else {
        return false;
    };
    let epoch = pane.chat.output_epoch;
    let turn = (pane.model.chat.generation, pane.model.chat.prompt);
    let subject = Subject::HandoverRead { shown, path: saved.to_owned(), call, turn, unattended: false };
    let step = Step { item: None, subject, target, then: Then::Choose, stage: Stage::Moving, due: now + STEP, epoch };
    start(tab, now, step, from)
}

/// Whether the Enter of a Yes on its way ([`approve_handover_read`]) goes although the window takes
/// no writes.
pub(super) fn handover_read_unattended(chat: &mut Chat, allowed: bool) {
    if let Some(Step { subject: Subject::HandoverRead { unattended, .. }, .. }) = &mut chat.question.step {
        *unattended = allowed;
    }
}

/// The Yes of the handover's Read went: that one call is not answered again.
fn handover_read_sent(chat: &mut Chat) {
    if let Some(Step { subject: Subject::HandoverRead { call, .. }, stage: Stage::Sent, .. }) = &chat.question.step
        && let Some(read) = &mut chat.handover_read
    {
        read.answered = Some(*call);
    }
}

/// User choices take priority, even if the screen has not yet moved or the card refuses the click.
pub(super) fn note_user_answer(chat: &mut Chat, hit: Hit) {
    if matches!(
        hit,
        Hit::Option(_)
            | Hit::FormOption(_, _)
            | Hit::Answer
            | Hit::ChatAbout
            | Hit::Deny
            | Hit::Escape
            | Hit::ApplyBlocked
            | Hit::Submit
            | Hit::ScreenSubmit
            | Hit::ScreenCancel
            | Hit::Background
            | Hit::StopAgent(_)
            | Hit::RunAnyway(_)
            | Hit::Approve
            | Hit::Retry
    ) {
        disarm_handover_read(chat, "the user answered the permission card");
    }
}

pub(super) fn disarm_handover_read(chat: &mut Chat, why: &str) {
    chat.drop_handover_read(why);
    if let Some(Step { subject: Subject::HandoverRead { path, .. }, stage, .. }) = &chat.question.step
        && *stage != Stage::Sent
    {
        super::in_place::read_gave_up(path, why);
        chat.question.step = None;
    }
}

/// The rewind's card is the one shown: while it runs or offers its choices, and once it stopped
/// only while no question, permission prompt or CLI menu needs the card (they come first).
fn rewind_shown(card: &Card, model: &Model) -> bool {
    let other = card.shown.is_some()
        || card.prompt.is_some()
        || card.blocked.is_some()
        || card.menu.is_some()
        || matches!(card_call(card, model).map(|p| p.kind), Some(Kind::Question(_)));
    card.rewind.as_ref().is_some_and(|r| !r.failed() || !other)
}

/// A click in the card. Writes nothing unless the screen shows the same prompt.
pub(super) fn press(tab: &mut Tab, now: Instant, hit: Hit) -> bool {
    if tab.stream.is_some() {
        let pane = tab.pane.as_mut().expect("Chat pane");
        pane.chat.question.expire_cooldown(now);
        if pane.chat.question.press_blocked_by_cooldown(hit, now) {
            pane.chat.question.cooling_notice = true;
            return true;
        }
        if matches!(hit, Hit::Option(_) | Hit::Escape | Hit::Close) && rewind_shown(&pane.chat.question, &pane.model) {
            return rewind::press(tab, now, hit);
        }
        // A stream tab's card answers the request by its id; no key goes anywhere.
        return stream_card::press(tab, now, hit);
    }
    let pane = tab.pane.as_mut().expect("Chat pane");
    pane.chat.question.expire_cooldown(now);
    // `More` only scrolls a long screen prompt; `blocked` enforces its own `prompt::SEEN`
    // dwell on every mark/apply action while still letting the user inspect other blocked calls.
    if pane.chat.question.press_blocked_by_cooldown(hit, now) {
        pane.chat.question.cooling_notice = true;
        if pane.chat.question.prompt.is_some() && matches!(hit, Hit::Option(_)) {
            pane.chat.question.error = Some(pane.chat.question.prompt_view.block_reason());
        }
        return true;
    }
    pane.chat.question.focus_notice = false;
    note_user_answer(&mut pane.chat, hit);
    // Cancel before syncing: the key's echo may already be waiting to
    // replace the painted menu. A page change discards the skip too.
    if hit == Hit::Escape && pane.chat.question.can_skip_pending() {
        pane.chat.question.skip_pending();
        return true;
    }
    let before = pane.chat.question.menu.as_ref().filter(|menu| menu.form.is_some()).cloned();
    pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen);
    let chat = &mut pane.chat;
    if !matches!(hit, Hit::Open | Hit::Denials(_) | Hit::ToggleWell)
        && chat.question.painted_revision.is_some_and(|stamp| stamp != (chat.question.revision, 0))
    {
        if chat.question.blocked.is_some() {
            chat.question.error = Some(blocked::LIST_CHANGED);
        } else if chat.question.prompt.is_some() {
            chat.question.error = Some(prompt::READ_ALL);
        }
        return true;
    }
    if !matches!(hit, Hit::Open | Hit::Denials(_))
        && chat
            .question
            .painted_form
            .as_ref()
            .or(before.as_ref())
            .is_some_and(|old| Some(old) != chat.question.menu.as_ref())
    {
        // Old coordinates or a keyboard action for the last painted page must not answer the
        // page now in the terminal (or the transcript's form if its call just arrived).
        return true;
    }
    match hit {
        Hit::Field => {
            chat.focus_question_field(None);
            return true;
        }
        Hit::FormField(qi) => {
            if let Some(Kind::Question(Some(questions))) = card_call(&chat.question, &pane.model).map(|p| p.kind)
                && form(questions)
            {
                let questions = questions.to_vec();
                chat.question.fit_form(&questions);
            }
            chat.focus_question_field(Some(qi));
            return true;
        }
        Hit::Open => {
            chat.open_drawer();
            return true;
        }
        Hit::ToggleWell => {
            chat.question.toggle_well();
            return true;
        }
        Hit::Denials(_) | Hit::Review | Hit::AskRetry => return denials::press(tab, now, hit),
        // The preview only looks: a press there selects (see `input.rs`), Copy is the window's.
        Hit::Preview(_) | Hit::CopyPreview(_) => return false,
        Hit::Option(_) | Hit::Escape | Hit::Close if rewind_shown(&chat.question, &pane.model) => {
            return rewind::press(tab, now, hit);
        }
        Hit::Option(_) | Hit::Answer
            if chat.question.step.is_some() && chat.question.menu.as_ref().is_some_and(|m| m.advance.is_some()) =>
        {
            let menu = chat.question.menu.clone().unwrap();
            return press_menu(tab, now, hit, menu);
        }
        _ if chat.question.step.is_some() => return false,
        _ => {}
    }
    // The screen's permission prompt comes before whatever the transcript's call would show.
    if let Some(prompt) = chat.question.prompt.clone() {
        return prompt::press(tab, now, hit, prompt);
    }
    if let Some(list) = chat.question.blocked.clone() {
        return blocked::press(tab, now, hit, list);
    }
    // A form's picks stay in the card until Submit: nothing is written, so nothing waits for them.
    let form = pending(&pane.model).and_then(|p| match p.kind {
        Kind::Question(Some(questions)) if form(questions) => Some((p.item, questions.to_vec())),
        _ => None,
    });
    if let Some((item, questions)) = form.clone()
        && matches!(hit, Hit::FormOption(_, _) | Hit::Option(_) | Hit::Answer | Hit::Submit)
    {
        let card = &mut pane.chat.question;
        card.fit_form(&questions);
        if hit != Hit::Submit && hit != Hit::Answer {
            return press_form(card, hit, &questions);
        }
        if busy(&mut pane.chat) {
            return true;
        }
        return submit_form(tab, now, item, questions);
    }
    let chat = &mut pane.chat;
    if busy(chat) {
        return true;
    }
    if hit == Hit::Background {
        return background::press_background(tab, now);
    }
    if let Hit::StopAgent(which) = hit {
        return background::press_stop(tab, now, which);
    }
    if let Hit::RunAnyway(answer) = hit {
        return run_anyway::press(tab, now, answer);
    }
    if let Some(menu) = chat.question.menu.clone() {
        return press_menu(tab, now, hit, menu);
    }
    let Some(Pending { item, kind, alone }) = pending(&pane.model) else { return false };
    let subject = match kind {
        Kind::Question(Some(questions)) if simple(questions) => Subject::Question(questions[0].clone()),
        // Esc and "Chat about this" act on the form's question the screen shows.
        Kind::Question(Some(questions)) if form.is_some() => {
            match (0..questions.len()).find(|&at| form_question(&tab.term.screen, questions, at).is_some()) {
                Some(at) => Subject::FormQuestion { questions: questions.to_vec(), at },
                None => {
                    pane.chat.question_failed(NOT_SHOWN);
                    return true;
                }
            }
        }
        Kind::Question(_) => {
            pane.chat.question_failed(TERMINAL_ONLY);
            return true;
        }
        Kind::Tool(kind) => {
            let needles = needles(kind, &pane.cwd);
            match tool_prompt(kind, alone, &pane.cwd, &tab.term.screen).filter(|s| s.matched) {
                Some(shown) if is_plan(kind) => Subject::Plan { choices: shown.choices },
                Some(shown) => Subject::Tool { needles, choices: shown.choices },
                None => {
                    pane.chat.question_failed(NOT_SHOWN_TOOL);
                    return true;
                }
            }
        }
    };
    if !ready(tab) {
        tab.pane.as_mut().unwrap().chat.question_failed(BLOCKED);
        return true;
    }
    let Some((menu, other, chat_row)) = read(&subject, &tab.term.screen, None) else {
        let question = matches!(subject, Subject::Question(_) | Subject::FormQuestion { .. });
        let error = if question { NOT_SHOWN } else { NOT_SHOWN_TOOL };
        tab.pane.as_mut().unwrap().chat.question_failed(error);
        return true;
    };
    if hit == Hit::Escape {
        return escape(tab, now, Some(item), subject);
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let shown = chat.question.shown.clone().unwrap_or_default();
    let text = if matches!(subject, Subject::FormQuestion { .. }) {
        let form_text = chat.question.form.any_text();
        if form_text.is_empty() { collapse(chat.question.field.text()) } else { form_text }
    } else {
        collapse(chat.question.field.text())
    };
    let (target, then) = match (&subject, hit) {
        (Subject::Question(q), Hit::Option(i)) if i < q.options.len() => (Some(i), Then::Choose),
        (Subject::Tool { choices, .. } | Subject::Plan { choices }, Hit::Option(i)) if i < choices.len() => {
            (Some(i), Then::Choose)
        }
        (Subject::Question(_), Hit::Answer) => match answer_text(&chat.question.field) {
            // The row shows no field of its own: a leading digit could pick a choice instead.
            Ok(text) if text.starts_with(|c: char| c.is_ascii_digit()) => {
                chat.question.error = Some(DIGIT_FIRST);
                return true;
            }
            Ok(text) => (other, Then::Type(text)),
            Err(error) => {
                chat.question.error = Some(error);
                return true;
            }
        },
        (Subject::Question(_) | Subject::FormQuestion { .. }, Hit::ChatAbout)
        | (Subject::Tool { .. } | Subject::Plan { .. }, Hit::Deny)
            if !text.is_empty() && chat.queue.is_some() && !(shown.amend && hit == Hit::Deny) =>
        {
            chat.question.error = Some(QUEUED_TEXT);
            return true;
        }
        (Subject::Question(_) | Subject::FormQuestion { .. }, Hit::ChatAbout) => (chat_row, Then::Chat(text)),
        (Subject::Tool { .. } | Subject::Plan { .. }, Hit::Deny) if text.is_empty() => (shown.deny, Then::Choose),
        (Subject::Tool { .. } | Subject::Plan { .. }, Hit::Deny) => match answer_text(&chat.question.field) {
            Ok(text) if shown.amend => (shown.deny, Then::Amend(text)),
            Ok(text) => (shown.deny, Then::Chat(text)),
            Err(error) => {
                chat.question.error = Some(error);
                return true;
            }
        },
        _ => return false,
    };
    let Some(target) = target else {
        chat.question_failed(NO_FIELD);
        return true;
    };
    let Some(from) = menu.highlight() else {
        chat.question_failed(CHANGED);
        return true;
    };
    chat.question.error = None;
    chat.question.focus = false;
    chat.question.form.active_field = None;
    chat.question.focus_target = None;
    let epoch = chat.output_epoch;
    let step = Step { item: Some(item), subject, target, then, stage: Stage::Moving, due: now + STEP, epoch };
    start(tab, now, step, from)
}

/// Keys on their way to the terminal (a message, a mode change, Ctrl+B): the card's must not mix
/// with them, and the click says so. A queued draft waits for the turn to end, which waits for
/// this answer: the answer goes first, under the same checks.
fn busy(chat: &mut Chat) -> bool {
    if chat.waiting().is_none() && !chat.enter_only() {
        return false;
    }
    let busy = chat.waiting().filter(|_| !chat.enter_only()).unwrap_or(SENDING);
    chat.question.error = Some(busy);
    chat.question.busy = Some(busy);
    true
}

/// A pick in an all-on-one-card form: nothing goes to the terminal before Submit.
fn press_form(card: &mut Card, hit: Hit, questions: &[Question]) -> bool {
    card.fit_form(questions);
    let (qi, oi) = match hit {
        Hit::FormOption(qi, oi) => (qi, oi),
        Hit::Option(oi) => (0, oi),
        _ => return false,
    };
    let Some(row) = card.form.chosen.get_mut(qi).filter(|row| oi < row.len()) else { return false };
    if questions[qi].multi_select {
        row[oi] = !row[oi];
    } else {
        let on = !row[oi];
        row.fill(false);
        row[oi] = on;
        if on && let Some(field) = card.form.fields.get_mut(qi) {
            field.clear();
        }
    }
    if let Some(m) = card.form.missing.get_mut(qi) {
        *m = false;
    }
    if let Some(r) = card.form.needs_review.get_mut(qi) {
        *r = false;
    }
    card.error = None;
    true
}

/// Submit: the card's answers, checked, then the first key, written only while the screen shows
/// the form's first question; `advance` sends the rest one checked key at a time.
fn submit_form(tab: &mut Tab, now: Instant, item: ItemId, questions: Vec<Question>) -> bool {
    let card = &mut tab.pane.as_mut().unwrap().chat.question;
    card.fit_form(&questions);
    let answers = match form_answers(&questions, &card.form) {
        Ok(answers) => answers,
        Err((bad_qi, error)) => {
            mark_form_missing(&questions, &mut card.form, bad_qi);
            card.error = Some(error);
            card.scroll_question_into_view(bad_qi);
            return true;
        }
    };
    if !ready(tab) {
        tab.pane.as_mut().unwrap().chat.question_failed(BLOCKED);
        return true;
    }
    let mut run = FormRun { questions, answers, expect: Expect::Opened(0), why: NOT_SHOWN };
    let next = form_next(&run, &tab.term.screen);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let (key, expect, why) = match next {
        Ok(next) => next,
        Err(error) => {
            chat.question_failed(error);
            return true;
        }
    };
    chat.question.error = None;
    chat.question.focus = false;
    chat.question.form.active_field = None;
    chat.question.focus_target = None;
    let epoch = chat.output_epoch;
    run.expect = expect;
    run.why = why;
    let subject = Subject::Form(run);
    let step =
        Step { item: Some(item), subject, target: 0, then: Then::Choose, stage: Stage::Moving, due: now + STEP, epoch };
    match write(tab, &key) {
        Ok(()) => tab.pane.as_mut().unwrap().chat.question.begin_step(step, now),
        Err(error) => tab.pane.as_mut().unwrap().chat.question_failed(error),
    }
    true
}

/// What the screen says about a form in flight. `may_act`: the window allows writes and the
/// screen changed since the last key.
fn look_form(screen: &Screen, step: &Step, run: &FormRun, now: Instant, may_act: bool) -> Action {
    let late = now >= step.due;
    if step.stage == Stage::Sent {
        return if late && screens::review(screen).is_some() {
            Action::Fail(NOT_CLOSED)
        } else if late {
            Action::Closed
        } else {
            Action::Wait
        };
    }
    match form_next(run, screen) {
        Ok((key, expect, why)) if may_act => Action::Key(key, expect, why),
        Ok(_) if late => Action::Fail(run.why),
        Err(error) if late => Action::Fail(error),
        _ => Action::Wait,
    }
}

/// Writes the first keys of a step whose menu shows its highlight on `from`.
fn start(tab: &mut Tab, now: Instant, mut step: Step, from: usize) -> bool {
    let target = step.target;
    if from == target && step.then == Then::Rest {
        return true;
    }
    let result = if from == target {
        arrived(tab, &mut step, now)
    } else {
        write_for(tab, &step.subject, &moves(from, target, &tab.term.screen))
    };
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    match result {
        Ok(()) => {
            if step.then != Then::Rest {
                chat.question.focus = false;
                chat.question.form.active_field = None;
                chat.question.focus_target = None;
            }
            chat.question.begin_step(step, now);
            handover_read_sent(chat);
        }
        Err(error) => {
            if let Subject::HandoverRead { path, .. } = &step.subject {
                super::in_place::read_gave_up(path, error);
            }
            chat.question_failed(error);
        }
    }
    true
}

/// Esc while the screen shows the same question, prompt or menu; then the step waits for it to close.
fn escape(tab: &mut Tab, now: Instant, item: Option<ItemId>, subject: Subject) -> bool {
    if !ready(tab) {
        tab.pane.as_mut().unwrap().chat.question_failed(BLOCKED);
        return true;
    }
    if read(&subject, &tab.term.screen, None).is_none() {
        tab.pane.as_mut().unwrap().chat.question_failed(CHANGED);
        return true;
    }
    let epoch = tab.pane.as_ref().unwrap().chat.output_epoch;
    let step = Step { item, subject, target: 0, then: Then::Choose, stage: Stage::Sent, due: now + RESULT, epoch };
    match write_for(tab, &step.subject, ESC) {
        Ok(()) => {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            chat.question.error = None;
            chat.question.focus = false;
            chat.question.form.active_field = None;
            chat.question.focus_target = None;
            chat.question.begin_step(step, now);
        }
        Err(error) => tab.pane.as_mut().unwrap().chat.question_failed(error),
    }
    true
}

/// A click in a CLI menu's card: the same checks, against the menu's title and choices.
fn press_menu(tab: &mut Tab, now: Instant, hit: Hit, shown: MenuShown) -> bool {
    if hit == Hit::Escape {
        if !shown.esc {
            tab.pane.as_mut().unwrap().chat.question_failed(NO_ESC);
            return true;
        }
        return escape(tab, now, None, shown.subject());
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let review = shown.form.as_ref().is_some_and(|form| !form.answers.is_empty());
    let (target, then) = match (hit, shown.other) {
        (Hit::ScreenSubmit, _) if review => (0, Then::Choose),
        (Hit::ScreenCancel, _) if review => (1, Then::Choose),
        (Hit::Option(target), _) if !review && target < shown.choices.len() => {
            let then = match screens::checkbox(&shown.choices[target]) {
                Some((checked, _)) if shown.question => Then::Toggle(!chat.question.checked(&shown, target, checked)),
                _ => Then::Choose,
            };
            (target, then)
        }
        // The user's own answer, typed on the question's "Type something" row.
        (Hit::Answer, Some((other, boxed))) => match answer_text(&chat.question.field) {
            // The row shows no field of its own: a leading digit could pick a choice instead.
            Ok(text) if text.starts_with(|c: char| c.is_ascii_digit()) => {
                chat.question.error = Some(DIGIT_FIRST);
                return true;
            }
            Ok(text) if boxed => (other, Then::Fill(text)),
            Ok(text) => (other, Then::Type(text)),
            Err(error) => {
                chat.question.error = Some(error);
                return true;
            }
        },
        _ => return false,
    };
    let card = &mut chat.question;
    if let Some(step) = &card.step {
        // Submit/Next ends this page. A second custom answer cannot use the
        // same input row once the first has been added.
        let duplicate_fill = matches!(then, Then::Fill(_)) && card.answer_pending();
        if duplicate_fill
            || !matches!(step.then, Then::Toggle(_) | Then::Fill(_))
            || card.queued.back().is_some_and(|i| matches!(i.then, Then::Choose | Then::Press(_)))
            || card.queued.len() >= QUEUE_LIMIT
        {
            card.error = Some(QUEUE_STOPPED);
        } else {
            card.error = None;
            if matches!(then, Then::Fill(_)) {
                card.lock_answer();
            }
            card.queued.push_back(MenuIntent { target, then, expires: now + QUEUE_WAIT });
        }
        return true;
    }
    card.error = None;
    start_menu(tab, now, shown.subject(), target, then)
}

fn start_menu(tab: &mut Tab, now: Instant, subject: Subject, target: usize, then: Then) -> bool {
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    if busy(chat) {
        chat.question.queued.clear();
        return true;
    }
    if !ready(tab) {
        tab.pane.as_mut().unwrap().chat.question_failed(BLOCKED);
        return true;
    }
    let from = read(&subject, &tab.term.screen, None).and_then(|(menu, ..)| menu.highlight());
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let Some(from) = from else {
        chat.question_failed(CHANGED);
        return true;
    };
    let epoch = chat.output_epoch;
    let step = Step { item: None, subject, target, then, stage: Stage::Moving, due: now + STEP, epoch };
    start(tab, now, step, from)
}

/// The highlight is on the target: choose it, open its comment field, or type first.
fn arrived(tab: &mut Tab, step: &mut Step, now: Instant) -> Result<(), &'static str> {
    let epoch = tab.pane.as_ref().unwrap().chat.output_epoch;
    match &step.then {
        Then::Type(text) | Then::Fill(text) => {
            write(tab, text.as_bytes())?;
            step.stage = Stage::Typing;
            step.due = now + STEP;
        }
        Then::Amend(_) => {
            write(tab, b"\t")?;
            step.stage = Stage::Opening;
            step.due = now + STEP;
        }
        Then::Choose | Then::Toggle(_) | Then::Chat(_) => {
            write_for(tab, &step.subject, b"\r")?;
            step.stage = Stage::Sent;
            step.due = now + RESULT;
        }
        Then::Press(key) => {
            write_for(tab, &step.subject, key)?;
            step.stage = Stage::Sent;
            step.due = now + RESULT;
        }
        // The highlight is where it was asked to be; `start` and `advance` end the step there.
        Then::Rest => {}
    }
    step.epoch = epoch;
    Ok(())
}

/// Moves an answer in flight on; true when the card changed.
pub(super) fn advance(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
    let pane = tab.pane.as_mut().expect("Chat pane");
    let card = &mut pane.chat.question;
    let expired = card.queued.front().is_some_and(|i| now >= i.expires);
    if expired {
        card.queued.clear();
        card.error = Some(QUEUE_STOPPED);
    }
    let cooled = pane.chat.question.expire_cooldown(now);
    let sending = pane.chat.question.sending_at.take_if(|at| now >= *at).is_some();
    let changed = expired
        | cooled
        | sending
        | pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen)
        | background::advance_background(tab, now)
        | background::advance_agent(tab, now, may_write)
        | run_anyway::advance(tab, now)
        | agent_send::advance(tab, now, may_write)
        | rewind::advance(tab, now, may_write);
    let changed = changed | tab.pane.as_mut().expect("Chat pane").chat.clear_busy();
    let pane = tab.pane.as_ref().expect("Chat pane");
    let Some(mut step) = pane.chat.question.step.clone() else { return changed };
    if step.item.is_some() && pending(&pane.model).map(|p| p.item) != step.item {
        // The transcript resolved or replaced the call; `sync_question` cleared the step.
        return changed;
    }
    let fresh = pane.chat.output_epoch != step.epoch;
    let action = match &step.subject {
        _ if !ready(tab) => Action::Fail(BLOCKED),
        Subject::HandoverRead { path, call, turn, .. }
            if step.stage != Stage::Sent
                && (*turn != (pane.model.chat.generation, pane.model.chat.prompt)
                    || handover_call(&pane.model, path) != Some(*call)
                    || prompt::handover_read(&tab.term.screen, path).is_none()) =>
        {
            Action::Fail(CHANGED)
        }
        Subject::Form(run) => look_form(&tab.term.screen, &step, run, now, may_write && fresh),
        subject => {
            let allowed = may_write || matches!(subject, Subject::HandoverRead { unattended: true, .. });
            look(&tab.term.screen, &step, now, allowed && fresh)
        }
    };
    let epoch = tab.pane.as_ref().unwrap().chat.output_epoch;
    let result = match action {
        Action::Wait => return changed,
        Action::Fail(error) => Err(error),
        Action::Closed => {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            chat.question.step = None;
            chat.hold(&step);
            // A screen question's typed answer has gone: the next question starts empty.
            if step.item.is_none() && matches!(step.then, Then::Type(_) | Then::Fill(_)) {
                chat.question.field.clear();
            }
            let card = &mut chat.question;
            if let Some(intent) = card.queued.pop_front() {
                // A Fill closes only on an exact echo (see look). A sent Enter
                // can also close on unrelated changes, so prove the tick first.
                if may_write
                    && fresh
                    && now < step.due
                    && let Some(menu) = &card.menu
                    && (matches!(step.then, Then::Fill(_)) || menu.confirms_toggle(&step))
                    && intent.applies_to(menu)
                {
                    let subject = menu.subject();
                    if intent.then == Then::Press(ESC) {
                        return escape(tab, now, None, subject);
                    }
                    return start_menu(tab, now, subject, intent.target, intent.then);
                }
                card.queued.clear();
                card.error = Some(QUEUE_STOPPED);
            }
            return true;
        }
        Action::Arrive if step.then == Then::Rest => {
            tab.pane.as_mut().unwrap().chat.question.step = None;
            return true;
        }
        Action::Arrive => arrived(tab, &mut step, now),
        Action::Type(text) => write(tab, text.as_bytes()).map(|()| {
            step.stage = Stage::Typing;
            step.due = now + STEP;
            step.epoch = epoch;
        }),
        Action::Enter => write(tab, b"\r").map(|()| {
            step.stage = Stage::Sent;
            step.due = now + RESULT;
        }),
        Action::Key(key, expect, why) => write(tab, &key).map(|()| {
            let sent = expect == Expect::Submitted;
            if let Subject::Form(run) = &mut step.subject {
                run.expect = expect;
                run.why = why;
            }
            step.stage = if sent { Stage::Sent } else { Stage::Moving };
            step.due = now + if sent { RESULT } else { STEP };
            step.epoch = epoch;
        }),
    };
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    match result {
        Ok(()) => {
            if step.then != Then::Rest {
                chat.question.focus = false;
                chat.question.form.active_field = None;
                chat.question.focus_target = None;
            }
            chat.question.step = Some(step);
            handover_read_sent(chat);
        }
        Err(error) => {
            if let Subject::HandoverRead { path, .. } = &step.subject {
                super::in_place::read_gave_up(path, error);
            }
            chat.question_failed(error);
        }
    }
    true
}

enum Action {
    Wait,
    Fail(&'static str),
    /// The answer went and the deadline passed with the prompt gone from the screen.
    Closed,
    Arrive,
    Type(String),
    Enter,
    /// A form's next key, what it should lead to, and what to say if it does not.
    Key(Vec<u8>, Expect, &'static str),
}

/// The text in the comment field open on the subject's highlighted `target` choice; `None` when
/// the screen shows no such field.
fn comment(subject: &Subject, screen: &Screen, target: usize) -> Option<String> {
    let (Subject::Tool { choices, .. } | Subject::Plan { choices }) = subject else { return None };
    let (menu, ..) = read(subject, screen, Some(target))?;
    (menu.highlight() == Some(target)).then_some(())?;
    menu.comment(target, choices.get(target)?)
}

/// What the screen says about an answer in flight. `may_act`: the window allows writes and the
/// screen changed since the last key.
fn look(screen: &Screen, step: &Step, now: Instant, may_act: bool) -> Action {
    let late = now >= step.due;
    let typed_text = match &step.then {
        Then::Type(text) | Then::Fill(text) | Then::Amend(text) => Some(text.as_str()),
        Then::Choose | Then::Toggle(_) | Then::Chat(_) | Then::Rest | Then::Press(_) => None,
    };
    match step.stage {
        // A menu that moved on (closed, or opened the next one) is done at once.
        Stage::Sent
            if may_act
                && matches!(
                    step.subject,
                    Subject::Menu { .. }
                        | Subject::ScreenForm(_)
                        | Subject::Panel { .. }
                        | Subject::Prompt(_)
                        | Subject::HandoverRead { .. }
                        | Subject::Blocked { .. }
                )
                && read(&step.subject, screen, None).is_none() =>
        {
            Action::Closed
        }
        Stage::Sent if late && read(&step.subject, screen, Some(step.target)).is_some() => Action::Fail(NOT_CLOSED),
        Stage::Sent if late => Action::Closed,
        Stage::Sent => Action::Wait,
        Stage::Moving => match read(&step.subject, screen, None) {
            Some((menu, ..)) if may_act && menu.highlight() == Some(step.target) => Action::Arrive,
            Some(_) if late => Action::Fail(NOT_MOVED),
            None if late => Action::Fail(CHANGED),
            _ => Action::Wait,
        },
        // Only a field the screen positively shows takes the text: on a menu row, digits pick choices.
        Stage::Opening => match comment(&step.subject, screen, step.target) {
            Some(typed) if may_act && typed.is_empty() => Action::Type(typed_text.unwrap_or_default().to_owned()),
            _ if late => Action::Fail(NO_COMMENT),
            _ => Action::Wait,
        },
        Stage::Typing => {
            let text = typed_text.unwrap_or_default();
            let typed = if matches!(step.then, Then::Amend(_)) {
                comment(&step.subject, screen, step.target).is_some_and(|typed| typed.contains(text))
            } else if matches!(step.subject, Subject::Menu { .. } | Subject::ScreenForm(_)) {
                // A question read from the screen: the row must read exactly the text, the rows
                // it wraps onto included, with the highlight still on it.
                read(&step.subject, screen, Some(step.target)).is_some_and(|(menu, ..)| {
                    menu.highlight() == Some(step.target) && entry_shows(&menu, step.target, text)
                })
            } else {
                read(&step.subject, screen, Some(step.target)).is_some_and(|(menu, ..)| {
                    menu.highlight() == Some(step.target)
                        && menu.rows_from(step.target).is_some_and(|rows| rows.contains(text))
                })
            };
            if typed && may_act && matches!(step.then, Then::Fill(_)) {
                Action::Closed
            } else if typed && may_act {
                Action::Enter
            } else if late {
                Action::Fail(NOT_TYPED)
            } else {
                Action::Wait
            }
        }
    }
}

/// A key while a docked card is shown. A newly appeared card ignores keys for its first
/// [`ARM_DELAY`]; Tab and arrows focus controls; Enter approves or activates only once a control
/// was focused. Non-docked overlays (denial strip, background strip) never capture composer keys.
pub(super) fn key(tab: &mut Tab, now: Instant, name: &KeyName, mods: Mods, text: Option<&str>) -> bool {
    let pane = tab.pane.as_mut().expect("Chat pane");
    let chat = &mut pane.chat;
    chat.question.expire_cooldown(now);
    let card_active =
        chat.question.docked() || chat.question.asks(&pane.model) || rewind_shown(&chat.question, &pane.model);
    if !card_active {
        chat.question.focus = false;
        chat.question.form.active_field = None;
        chat.question.focus_target = None;
        return false;
    }
    // A newly appeared card ignores all keys for its first half second.
    if chat.question.is_cooling(now) {
        if matches!(
            name,
            KeyName::Enter
                | KeyName::Space
                | KeyName::Escape
                | KeyName::Tab
                | KeyName::Up
                | KeyName::Down
                | KeyName::Left
                | KeyName::Right
        ) {
            chat.question.cooling_notice = true;
        }
        return true;
    }
    if *name == KeyName::Escape && mods.none() && chat.question.can_skip_pending() {
        return press(tab, now, Hit::Escape);
    }
    // Tab / Shift+Tab navigates across all controls on the card (and wraps).
    if *name == KeyName::Tab && !mods.ctrl && !mods.alt && chat.step_focus(&pane.model, !mods.shift, true) {
        return true;
    }
    // ↑ and ↓ navigate controls (and step previews when a preview question has no focus yet).
    if mods.none() && matches!(name, KeyName::Up | KeyName::Down) {
        let down = *name == KeyName::Down;
        if chat.question.focus_target.is_none() && chat.question.previews.step(down) {
            if let Some((qi, at)) = chat.question.previews.shown_option() {
                let hit = match card_call(&chat.question, &pane.model).map(|p| p.kind) {
                    Some(Kind::Question(Some(qs))) if form(qs) => Hit::FormOption(qi, at),
                    _ => Hit::Option(at),
                };
                chat.apply_focus_target(hit, None);
            }
            return true;
        }
        if chat.step_focus(&pane.model, down, false) {
            return true;
        }
    }
    // ← and → step focus when not editing text.
    if mods.none()
        && !chat.question.focus
        && matches!(name, KeyName::Left | KeyName::Right)
        && chat.step_focus(&pane.model, *name == KeyName::Right, false)
    {
        return true;
    }
    // Ctrl+Enter submits an all-on-one-card form from anywhere inside it (never approves a permission).
    let is_form_card = matches!(
        card_call(&chat.question, &pane.model).map(|p| p.kind),
        Some(Kind::Question(Some(questions))) if form(questions)
    );
    if mods.ctrl && !mods.alt && *name == KeyName::Enter && is_form_card {
        press(tab, now, Hit::Submit);
        return true;
    }
    // Space activates a keyboard-focused non-field control.
    if mods.none()
        && *name == KeyName::Space
        && !chat.question.focus
        && let Some(hit) = chat.question.focus_target
    {
        press(tab, now, hit);
        return true;
    }
    // Focused text field editing (Enter, Escape, and text keys).
    if chat.question.focus {
        if let Some(qi) = chat.question.form.active_field {
            match name {
                KeyName::Enter if mods.none() => {
                    // Enter in an Other field moves to the next Other field and never submits
                    // unless Submit answers is explicitly focused (or Ctrl+Enter is pressed).
                    let next_field = chat
                        .question
                        .focus_stops_for(&pane.model)
                        .into_iter()
                        .find(|(hit, _)| matches!(hit, Hit::FormField(next) if *next > qi));
                    if let Some((hit, span)) = next_field {
                        chat.apply_focus_target(hit, span);
                    } else {
                        chat.question.focus = false;
                        chat.question.form.active_field = None;
                        chat.question.focus_target = None;
                    }
                }
                KeyName::Escape => {
                    note_user_answer(chat, Hit::Escape);
                    chat.question.focus = false;
                    chat.question.form.active_field = None;
                    chat.question.focus_target = None;
                }
                _ => {
                    if let Some(field) = chat.question.form.fields.get_mut(qi) {
                        field.set_undo(true);
                        if field.handle_key(name, mods, text, true).is_some() {
                            chat.question.form_field_edited(qi, &pane.model);
                        }
                    }
                }
            }
            return true;
        }
        match name {
            KeyName::Enter if mods.none() => {
                let hit = if chat.question.approval { Hit::Deny } else { Hit::Answer };
                press(tab, now, hit);
            }
            KeyName::Escape => {
                note_user_answer(chat, Hit::Escape);
                chat.question.focus = false;
                chat.question.focus_target = None;
            }
            _ => {
                chat.question.field.set_undo(true);
                if chat.question.field.handle_key(name, mods, text, true).is_some() {
                    chat.question.error = None;
                }
            }
        }
        return true;
    }
    // Enter outside a text field: approves or activates ONLY once a control was focused via Tab/arrows.
    if mods.none() && *name == KeyName::Enter {
        if let Some(hit) = chat.question.focus_target {
            press(tab, now, hit);
        } else {
            chat.question.focus_notice = true;
        }
        return true;
    }
    false
}

pub(super) fn text(chat: &mut Chat, model: &Model, now: Instant, text: &str) -> bool {
    chat.question.expire_cooldown(now);
    let card_active = chat.question.docked() || chat.question.asks(model) || rewind_shown(&chat.question, model);
    if !card_active {
        chat.question.focus = false;
        chat.question.form.active_field = None;
        chat.question.focus_target = None;
        return false;
    }
    if chat.question.is_cooling(now) {
        return true;
    }
    if !chat.question.focus {
        return false;
    }
    if let Some(qi) = chat.question.form.active_field {
        if let Some(field) = chat.question.form.fields.get_mut(qi) {
            field.set_undo(true);
            field.insert(text);
            chat.question.form_field_edited(qi, model);
        }
        return true;
    }
    chat.question.field.set_undo(true);
    chat.question.field.insert(text);
    true
}

const CHOICE: f32 = 28.0;
const LINE: f32 = 16.0;
const FIELD: f32 = 30.0;
const STATUS: f32 = 22.0;
/// Maximum lines kept for a tool's detail well so huge inputs remain bounded in memory.
const MAX_WELL_LINES: usize = 4000;
/// The summary of a call built from its request alone (`stream_card`), never a transcript's.
pub(super) const REQUEST_SUMMARY: &str = "\u{0}request";
const BODY_LINES: usize = 4;
/// The widest a usage bar is drawn.
const BAR_W: f32 = 320.0;

/// A row copied from the CLI: a spinner row keeps its glyph in a fixed-width slot (as the working
/// line does), so the animation does not move the text after it.
#[allow(clippy::too_many_arguments)]
fn copied_row(p: &mut Painter, face: Face, size: f32, x: f32, cy: f32, text: &str, color: Rgb, max: f32) {
    if crate::view::working::spinner_row(text) {
        crate::view::working::draw_line(p, size, x, cy, text, color, max);
    } else {
        p.text(face, size, x, cy, text, color, max);
    }
}

/// The tool call as the transcript has it: all lines for the scrollable well, plus any lines
/// past `MAX_WELL_LINES`.
pub(super) fn detail(kind: &ItemKind) -> (Vec<String>, usize) {
    let ItemKind::Tool { summary, file_path, card, .. } = kind else { return (Vec::new(), 0) };
    if is_plan(kind) {
        // A plan built from its request alone is not in the conversation: the card shows it.
        if summary == REQUEST_SUMMARY
            && let Some(ToolCard::Plan(plan)) = card
        {
            let mut lines: Vec<String> = plan.lines().map(str::to_owned).collect();
            let more = lines.len().saturating_sub(MAX_WELL_LINES);
            lines.truncate(MAX_WELL_LINES);
            return (lines, more);
        }
        return (vec!["The plan is shown above, in the conversation.".to_owned()], 0);
    }
    let mut lines: Vec<String> = match card {
        Some(ToolCard::Shell { command, .. }) => command.lines().map(str::to_owned).collect(),
        Some(ToolCard::Edit { path, added, removed, lines, .. }) => {
            std::iter::once(format!("{path}  +{added} −{removed}")).chain(lines.iter().cloned()).collect()
        }
        _ => file_path
            .iter()
            .flat_map(|s| s.lines().map(str::to_owned))
            .chain(summary.lines().map(str::to_owned).filter(|s| !s.is_empty()))
            .collect(),
    };
    let more = lines.len().saturating_sub(MAX_WELL_LINES);
    lines.truncate(MAX_WELL_LINES);
    (lines, more)
}

fn tool_title(kind: &ItemKind) -> String {
    let ItemKind::Tool { name, .. } = kind else { return String::new() };
    if is_plan(kind) {
        return "Claude's plan is ready".to_owned();
    }
    match name.strip_prefix("mcp__").and_then(|s| s.split_once("__")) {
        Some((server, tool)) => format!("Claude wants to use {server} / {tool}"),
        None => format!("Claude wants to use {name}"),
    }
}

/// The share of Chat's height a card may take: one that shows a prompt whole (read from the
/// screen alone) may take more.
const CARD_SHARE: f32 = 0.72;
const PROMPT_SHARE: f32 = 0.86;

/// Gives the card its place. A card that waits for an answer (a question, a permission prompt,
/// a CLI menu, the list of blocked calls, a rewind) stands where the composer is, as wide as the
/// composer's box, and the conversation ends over it. The background agents and the denied
/// permissions do not stop a message: they sit over the composer.
/// A call or screen form, the card's inner width and scale (as bits).
type KeptKey = (u64, Option<ItemId>, u32, u32);

/// A screen form keeps its first height and scrolls longer pages. An all-in-one
/// transcript form may grow to show validation errors, then keeps that height.
fn kept_height(kept: &mut Option<(KeptKey, f32)>, key: Option<KeptKey>, natural: f32) -> f32 {
    let before = match (key, *kept) {
        (Some(key @ (_, None, ..)), Some((was, h))) if was == key => return h,
        (Some(key), Some((was, h))) if was == key => h,
        _ => 0.0,
    };
    let h = natural.max(before);
    *kept = key.map(|key| (key, h));
    h
}

pub(super) fn place(chat: &mut Chat, model: &Model) {
    chat.question.hit = None; // Only a field painted in this frame may take a drag.
    chat.question.form.hits.fill(None);
    let frame = chat.layout.box_frame;
    let inner_w = (frame.w - 2.0 * cards::INSET).max(1.0);
    if let Some(Kind::Question(Some(questions))) = card_call(&chat.question, model).map(|p| p.kind)
        && form(questions)
    {
        // Owned: a call built from the request lives in the card itself.
        let questions = questions.to_vec();
        chat.question.fit_form(&questions);
    }
    let rewind = rewind_shown(&chat.question, model);
    // A permission prompt read from the screen is shown whole: it may take more of the window
    // than the other cards, and wraps its rows at the card's width.
    let screen_prompt = chat.question.prompt.is_some() && !rewind;
    // The cards that are not laid out from parts give their height inside the same padding.
    let old = |inside: f32| 2.0 * cards::INSET + inside - 6.0;
    let mut parts = cards::parts(chat, model, inner_w);
    if chat.question.json
        && let Some(parts) = &mut parts
    {
        cards::no_terminal(parts);
    }
    if let Some(parts) = &mut parts {
        let questions = match card_call(&chat.question, model).map(|p| p.kind) {
            Some(Kind::Question(Some(questions))) if !questions.is_empty() => questions.to_vec(),
            _ => Vec::new(),
        };
        let scale = chat.question.scale();
        preview::lay_all(&mut chat.question, parts, inner_w, scale, &questions);
        cards::wrap_notes(parts, inner_w, scale);
    } else {
        chat.question.previews.clear();
    }
    let (wanted, docked) = if rewind {
        (chat.question.rewind.as_ref().map(|r| old(rewind::height(r))), true)
    } else if screen_prompt {
        (Some(prompt::height(&mut chat.question, frame.w)), true)
    } else if let Some(inside) = blocked::height(&mut chat.question, inner_w) {
        (Some(old(inside)), true)
    } else if let Some(parts) = &parts {
        (Some(cards::height(parts, cards::Density::Roomy)), true)
    } else if let Some(inside) = run_anyway::height(&chat.question, inner_w) {
        (Some(old(inside)), false)
    } else if let Some(inside) = background::height(&chat.question) {
        (Some(old(inside)), false)
    } else {
        (None, false)
    };
    // With no other card, the current turn's denied permissions: a strip with their count, or
    // their list. Its height is its own.
    chat.question.denials_only = wanted.is_none();
    // Under another card the count stays in view, on a line of that card's own over what it asks.
    let denied_row = if wanted.is_some() && !chat.question.denials.is_empty() { denials::ROW } else { 0.0 };
    chat.question.denied_row = denied_row;
    let wanted = wanted.map(|h| h + denied_row);
    let Some(wanted) = wanted.or_else(|| denials::height(&chat.question)) else {
        chat.question.rect = Rect::default();
        chat.question.docked = false;
        chat.question.typed_away = false;
        chat.question.laid = None;
        chat.question.natural = 0.0;
        chat.question.tallest = None;
        chat.question.scroll = 0.0;
        chat.question.well_scroll = 0.0;
        chat.question.well_expanded = false;
        chat.question.well_rect = None;
        chat.question.well_over = 0.0;
        return;
    };
    chat.question.natural = wanted;
    chat.question.docked = docked;
    chat.question.typed_away &= docked;
    let conversation = &mut chat.layout.conversation;
    if docked {
        // From the top of the conversation to the foot of the composer's box.
        let whole = (frame.bottom() - conversation.y).max(0.0);
        let room = ((whole - 40.0) * if screen_prompt { PROMPT_SHARE } else { CARD_SHARE }).floor().max(0.0);
        let mut h = wanted.min(room);
        if let Some(parts) = &mut parts {
            // Denser, then shorter where it can be read elsewhere; what still does not fit scrolls.
            chat.question.density = cards::fit(parts, room - denied_row, chat.question.well_expanded);
            chat.question.natural = cards::height(parts, chat.question.density) + denied_row;
            let question = card_call(&chat.question, model)
                .filter(|p| matches!(p.kind, Kind::Question(Some(_))))
                .map(|p| (model.chat.generation, Some(p.item)))
                .or_else(|| {
                    chat.question
                        .menu
                        .as_ref()
                        .filter(|m| m.question && (m.form.is_some() || m.advance.is_some()))
                        .map(|_| (chat.question.appearance_gen, None))
                })
                .map(|(generation, item)| (generation, item, inner_w.to_bits(), chat.question.scale().to_bits()));
            let kept = kept_height(&mut chat.question.tallest, question, chat.question.natural);
            h = kept.min(room);
        }
        chat.question.rect = Rect::new(frame.x, frame.bottom() - h, frame.w, h);
        conversation.h = (chat.question.rect.y - 10.0 - conversation.y).max(0.0);
        // Nothing of the composer is shown: its pickers close.
        chat.commands.open = false;
        chat.popups.close();
    } else {
        let h = wanted.min((conversation.h * 0.6).floor()).max(0.0);
        chat.question.rect = Rect::new(frame.x, conversation.bottom() - h - 8.0, frame.w, h);
        conversation.h = (conversation.h - h - 16.0).max(0.0);
    }
    // The parts as laid out are the ones drawn: the two cannot disagree, and the question is
    // measured once a frame.
    chat.question.laid = parts;
    prompt::fit(&mut chat.question);
}

/// What the card draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Body {
    Rewind,
    Prompt,
    Blocked,
    Parts,
    RunAnyway,
    Background,
    /// The denied permissions' strip, alone.
    Denials,
}

/// What the card draws in this frame, by the tests `place` laid it out with: one body, and the
/// denials' count over it only when layout made room for that line (`denied_row`). The strip is
/// drawn only where layout chose it alone: a card laid out for something that is gone by the time
/// it is drawn ("Run in background" moved onto its command's line in this frame) draws nothing,
/// never the strip under the count's line, which read "✗ N permissions denied" twice (review,
/// 2026-12-03; the same pattern as the "0 permissions denied" flash).
fn body(card: &Card, model: &Model) -> Option<Body> {
    Some(if rewind_shown(card, model) {
        Body::Rewind
    } else if card.prompt.is_some() {
        Body::Prompt
    } else if card.blocked.is_some() {
        Body::Blocked
    } else if card.laid.is_some() {
        Body::Parts
    } else if card.run_anyway.is_some() {
        Body::RunAnyway
    } else if background::height(card).is_some() {
        Body::Background
    } else if card.denials_only && !card.denials.is_empty() {
        Body::Denials
    } else {
        return None;
    })
}

pub(super) struct Draw<'a> {
    pub pal: &'a Palette,
    /// The terminal theme's colours: a preview is drawn in them.
    pub scheme: mdshared_ui::termview::Scheme,
    pub hover: Option<Target>,
    pub focused: bool,
    /// When this frame is painted: a prompt read from the screen notes when it was first shown.
    pub now: Instant,
}

impl Draw<'_> {
    /// The card: in the composer's place while it waits for an answer, else over the composer.
    /// Called by the Chat painter.
    pub(super) fn card(&self, p: &mut Painter, chat: &mut Chat, model: &Model, hits: &mut Vec<(Rect, Target)>) {
        chat.question.painted_form = None;
        chat.question.painted_revision = Some((chat.question.revision, 0));
        chat.question.painted_tasks = chat.question.agents.iter().map(|a| a.task.clone()).collect();
        chat.question.well_rect = None;
        chat.question.well_over = 0.0;
        chat.question.previews.clear_hits();
        chat.question.focus_stops.clear();
        chat.question.expire_cooldown(self.now);
        let r = chat.question.rect;
        // What was laid out can have nothing left to show by the time it is drawn: "Run in
        // background" went onto the command's own line while the conversation was drawn in this
        // frame. No card is drawn then; before, it fell through to the denials' strip and read
        // "✗ 0 permissions denied" for a frame (owner, 2026-12-03).
        let Some(body) = body(&chat.question, model).filter(|_| r.h > 0.0) else { return };
        if chat.question.docked {
            if chat.question.painted_gen != Some(chat.question.card_gen) {
                chat.question.painted_gen = Some(chat.question.card_gen);
                chat.question.armed_at = Some(self.now + ARM_DELAY);
                chat.question.focus_target = None;
                chat.question.cooling_notice = false;
                chat.question.focus_notice = false;
            }
        } else {
            chat.question.painted_gen = None;
            chat.question.armed_at = None;
            chat.question.cooling_notice = false;
        }
        let pal = self.pal;
        if chat.question.docked {
            // The composer's own box: same width, radius, surface and shadow; accented border
            // when keyboard-focused, matching OpenCode's cards.
            let focused_card = self.focused && (chat.question.focus_target.is_some() || chat.question.focus);
            crate::view::look::raised_box(p, pal, r, focused_card);
        } else {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
        }
        let clip = p.clip(r);
        let first = hits.len();
        let whole = r;
        let r = if chat.question.denied_row > 0.0 && body != Body::Denials {
            self.denied_line(p, chat, r);
            Rect::new(r.x, r.y + chat.question.denied_row, r.w, (r.h - chat.question.denied_row).max(0.0))
        } else {
            r
        };
        // A question is measured at the window's scale: a new one lays the card out again.
        if chat.question.painted_scale != p.scale {
            chat.question.painted_scale = p.scale;
            chat.question.relayout = true;
        }
        // The cards drawn from the top scroll as a whole when taller than their room (the wheel
        // over them); the parts' card keeps its foot in view (`Draw::parts`), and a prompt read
        // from the screen scrolls its own rows.
        let over = (chat.question.natural - whole.h).max(0.0).floor();
        let lift = if chat.question.laid.is_some() || chat.question.prompt.is_some() {
            0.0
        } else {
            chat.question.scroll_parts(over)
        };
        let inner = Rect::new(
            r.x + cards::INSET,
            r.y + cards::INSET - lift,
            r.w - 2.0 * cards::INSET,
            r.h - 2.0 * cards::INSET,
        );
        match body {
            Body::Rewind => self.rewind(p, chat, inner, hits),
            Body::Prompt => {
                let clip = p.clip(r);
                self.prompt(p, chat, r, hits);
                p.restore(clip);
                cards::clip_hits(hits, first, r);
            }
            Body::Blocked => self.blocked(p, chat, inner, hits),
            Body::Parts => {
                if let Some(parts) = chat.question.laid.take() {
                    chat.question.painted_form =
                        chat.question.menu.as_ref().filter(|menu| menu.form.is_some()).cloned();
                    self.parts(p, chat, r, &parts, hits);
                    chat.question.laid = Some(parts);
                }
            }
            Body::RunAnyway => self.run_anyway(p, chat, inner, hits),
            Body::Background => self.background(p, chat, inner, hits),
            Body::Denials => {
                self.denials(p, chat, Rect::new(r.x, r.y - lift, r.w, r.h.max(chat.question.natural)), hits)
            }
        }
        p.restore(clip);
        // Nothing outside the card takes a click meant for it.
        cards::clip_hits(hits, first, whole);
    }
}

#[cfg(test)]
mod tests;

/// A rewind card as tests see it: stopped, its error, its choices, its rows.
#[cfg(test)]
pub(in crate::view::chat) type RewindProbe = (bool, Option<&'static str>, Vec<String>, Vec<String>);

#[cfg(test)]
impl Card {
    /// For pictures: a rewind from a prompt bubble whose first keys went.
    pub(in crate::view::chat) fn rewinding(&mut self, prompt: &str) {
        self.rewind = Some(rewind::Rewind::entering(prompt));
    }

    /// For pictures: the rewind's choices are on screen and the card offers them.
    pub(in crate::view::chat) fn rewind_choosing(&self) -> bool {
        self.rewind.as_ref().is_some_and(|r| r.choosing() && r.actions.is_some())
    }

    /// For tests outside this module: the rewind card's state (stopped, error, choices, rows).
    pub(in crate::view::chat) fn rewind_card(&self) -> Option<RewindProbe> {
        let card = self.rewind.as_ref()?;
        let actions = card.actions.clone();
        Some((
            card.failed(),
            card.error,
            actions.as_ref().map(|a| a.choices.clone()).unwrap_or_default(),
            actions.map(|a| a.body).unwrap_or_default(),
        ))
    }

    /// For tests outside this module: whether a step is in flight, and the card's notice.
    pub(in crate::view::chat) fn probe(&self) -> (bool, Option<&'static str>) {
        (self.step.is_some(), self.error)
    }
}
