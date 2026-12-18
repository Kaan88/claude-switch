//! The check that finds a Claude Code update which draws its screens differently: Chat's readers
//! over fresh recordings (`tools/screen-recorder`, `recorder compat`), compared with what each
//! state is expected to read as (`tools/screen-recorder/expect/<script>.expect`).
//!
//! An expectation file has a `[state]` section per snapshot of its script and `key = value` lines
//! under it; `#` starts a comment. Only the keys a section names are compared. In a value `*`
//! stands for any text, runs of blanks count as one, and `\n` is a line break; ` || ` between
//! values accepts any of them (for what Claude Code does one way or the other from run to run,
//! said in a comment beside it). The keys:
//!
//! - `kind`: what the screen is to Chat, the first that fits of `full-screen`, `blocked` (the
//!   list of calls auto mode blocked), `plan`,
//!   `permission`, `permission-unread` (looks like a prompt, cannot be answered), `rewind`,
//!   `rewind-actions`, `review`, `question`, `menu`, `panel`, `menu-unread`, `working`, `idle`
//!   (the empty input), `input` (the input holds text), `unknown`.
//! - `input`: the one-row input's text (`-` when it is not read), `send`: `yes` when a message may
//!   be sent now, `working`, `attention` (the tab asks for a permission), `esc`: `yes` or `no`;
//!   `mode`: the permission mode under the input (`-` for none); `queue`: `yes` when messages
//!   wait in Claude Code's queue under its "Queued · ctrl+x ctrl+s to send now" row (Chat's
//!   Send now writes that key only then); `shell`: the command on the input in Claude Code's shell
//!   mode, read as `! command` on the cursor's row (`-` when the row is no such input).
//! - `ultracode`: Claude Code's own Ultracode as the effort chip reads it from the screen, `on`,
//!   `off` or `-` (the screen does not say); `replied`: the same from the newest `/effort` reply
//!   near the input ("Ultracode on (this session only): …", "Ultracode off. …").
//! - `effort-at`: the level the `/effort` panel's marker is at (`-` without the panel);
//!   `this-session`: `yes` when its footer offers `s` (this session only); `effort-reply`: the
//!   newest "Set effort level to …" reply, `<level> this session` or `<level> saved`.
//! - `title`: the question asked (a question, a permission prompt, the plan approval), a panel's
//!   title, the prompt a rewind quotes. `choices`: the rows joined with ` | `, `count`: how many,
//!   `highlight`: the highlighted row's text, `body`: a permission prompt's rows above its
//!   question, `request`: every row of the prompt from its top rule to its question, as the card
//!   for a prompt no pending call covers shows it (`-` when the top is off the screen),
//!   `warning`: the rows of Claude Code's warning about where a file tool really writes ("This
//!   will modify … via a symlink"; `-` for none, or when the top is off the screen),
//!   `tell` and `keep`: the declining row of a prompt and of the plan approval,
//!   `notes`: a question's descriptions, `rows`: a panel's rows, `answers`: a review's
//!   `question = answer` pairs.
//! - For the list of blocked calls: `title` is the tab's note, `choices` its calls, `body` the
//!   highlighted call's rows, `marks` each call's mark (`none`, `approve`, `retry`), `pending` the
//!   row saying what Esc will do (`-` for none) and `esc-does` the footer's words for it.
//! - `answer`: this text reads back exactly on the highlighted row ("Type something");
//!   `lines` and `wrapped`: the input shows this text of several lines, or this long line.
//! - `sent`: the input shows this message as Chat's echo check before Enter takes it into a
//!   running turn (as typed, wrapped, or as Claude Code's paste marker).
//! - `shows` and `hides`: every text of the value (` | ` between them) is somewhere on the screen,
//!   or none is (a resumed branch shows the turns before its cut and none after).
//! - `dialog`: the readers of menus, questions and dialogs that find one on the screen (`menu`,
//!   `panel`, `permission`, `review`, `attention`, …, commas between), `none` when none does.
//! - `activity`: the name of another snapshot of the script whose rows down to the input box's
//!   bottom rule are the same ([`screen::activity_digest`]): what redraws under it (the list of
//!   background agents and their timers) is no activity, and keeps no screen from going quiet.
//! - `agents`: the agent list under the input as Chat reads it: who has its keys (`input`,
//!   `select`, `stop` with "x to stop", `clear` with "x to clear") and the highlighted row (`main`
//!   or `type description`), as `select · main`; `-` when Chat reads no list. `viewing`: the agent
//!   the empty input's placeholder names while Claude Code shows one ("Message @name…"), `-` for
//!   none.
//! - `side`: `yes` when a box stands beside a question's choices (an option's preview), which
//!   Chat leaves out when it reads the question: every key but `shows`, `hides` and `side` is
//!   read from the screen without it.
//! - `card`: the first row the terminal card would show (`view/chat/terminal_card.rs`):
//!   `call: ` and the call's text (`Bash(…)`) when it starts at a tool call, whether its bullet
//!   (`●` or `⏺` at column 0, which blinks while the call runs) is lit or not; `bullet: ` and
//!   the text after it for a message's bullet; `top: ` and its text when the card falls back to
//!   the bottom rows; `-` for an empty screen.
//!
//! A state can also be a file the script wrote instead of a snapshot, and its keys are about that:
//!
//! - A transcript copy (`tscopy`, `<state>.jsonl`), as the app's transcript reader reads it:
//!   `prompts` (each prompt, ` (during a turn)` after one sent while a turn ran, ` [N pictures]`),
//!   `pictures` (`yes` when every picture of such a message loads, `none` when it has none),
//!   `turn` (the prompt that started the newest turn: a message sent during a turn starts none),
//!   `answers` (Claude's answers), `thinking` (the `thinkingDisplay` values of records with
//!   thinking, `-` for none), `phase` (the newest record's phase as the app reads it: `active`,
//!   `end-turn`, `unknown`, `-` for none; after a local command such as `/cost` typed at rest,
//!   `end-turn` when its output ended it), `asked` (each `AskUserQuestion` call as
//!   `headers (N previews, M multi-select, state)`, the state `running` while it waits: whether
//!   the transcript holds a question while the terminal asks it; `-` for none), `outputs` (each command output row as `name: colours`
//!   when the reader kept colour codes (SGR) beside its text, which Chat draws as the terminal
//!   does, or `name: plain`; `-` for none). With `agentcopy` (the `subagents` folder kept beside
//!   the copy): `agents` (each agent as `type: description: end`, the end as the reader reads it,
//!   `Finished from Notification` or `-`) and `agent-prompts` (the prompts of the agents' own
//!   transcripts, their tasks and the messages sent to them). `tasks`: the task list Chat shows for
//!   it, each as `content (Status)` (`content (Status, from a rewound turn)` for one a rewind
//!   replaced the turn of), `-` for none.
//! - What Claude Code keeps for a session's tasks (`taskfiles`, the `<state>.tasks/` folder):
//!   `holds` (the value when a file there contains it, else `not found`) and `lacks` (the value
//!   when none does, else `found`).
//! - The memory folder Claude Code was told to keep (`memfiles`, the `<state>.memory/` folder, in
//!   a script with `#: memory-root`): `files` (the files' names, ` | ` between, `-` for none), and
//!   `holds` and `lacks` as above. Claude Switch tells a further account whose `projects` folder is
//!   a link where its memory is, with a variable internal to Claude Code: `memory-write` checks
//!   that a memory file then lands there, and that Claude Code did not ask first.
//! - A branch (`branch`, `<state>.json` and `<state>.id`): `resumed` (`yes` when Claude Code
//!   answered under the copy's id) and `words` (which of alpha, bravo and charlie the answer names).
//! - `claude --help` (`help`, `<state>.help.txt`): `flags` (the text itself when every flag of it is
//!   listed, else the missing ones).
//! - A live record (`live`, `<state>.live.json` and `<state>.transcripts/`), compared with the
//!   script's `before` state; read from it even when the state also has a screen: `session` (what
//!   the record names now: the `same` session as before, the one the earlier transcript's
//!   `continued-in` names (`continued`), another (`new`), `none`), `continued-in` (`yes` when the
//!   app's reader finds that record in the earlier transcript), `forks` (how each transcript whose
//!   `derived-from` names the earlier session came from it, ` | ` between, `-` for none),
//!   `prompts` (the prompts of the transcript of the session the record names, as for a transcript
//!   copy) and `fork-prompts` (the same of the one derived transcript).
//!
//! `cargo test -p claude-switch cli_compat -- --ignored --nocapture` with `CS_COMPAT_RECORDINGS`
//! (a folder per script, `<script>/<state>.ansi`; absolute, as the test runs in the crate's
//! folder). `CS_COMPAT_EXPECT` names another expectations folder, `CS_COMPAT_ONLY` the scripts to
//! check (commas between), `CS_COMPAT_SUMMARY` a file for the result as JSON.
use std::path::Path;

use super::recorded::*;
use super::*;
use crate::view::chat::submission::screen;

const NONE: &str = "-";

fn yes(value: bool) -> String {
    if value { "yes" } else { "no" }.to_owned()
}

fn kind(s: &Screen) -> &'static str {
    if s.modes().alt_screen {
        "full-screen"
    } else if blocked(s).is_some() {
        "blocked"
    } else if plan(s).is_some() {
        "plan"
    } else if permission(s).is_some() {
        "permission"
    } else if permission_like(s) {
        "permission-unread"
    } else if rewind_list(s).is_some() {
        "rewind"
    } else if rewind_actions(s).is_some() {
        "rewind-actions"
    } else if review(s).is_some() {
        "review"
    } else if let Some(panel) = panel(s) {
        match panel {
            Panel { question: true, .. } => "question",
            Panel { menu: Some(_), .. } => "menu",
            _ => "panel",
        }
    } else if screen::menu(s) {
        "menu-unread"
    } else if screen::working(s) {
        "working"
    } else if screen::clean_prompt(s) {
        "idle"
    } else if screen::shows_some_input(s) {
        "input"
    } else {
        "unknown"
    }
}

/// The choices of whatever the screen shows, with the highlighted one.
fn choices(s: &Screen) -> (Vec<String>, Option<usize>) {
    let of = |menu: &Menu| (menu.texts(), menu.highlight());
    if let Some(list) = blocked(s) {
        of(&list.menu)
    } else if let Some(menu) = plan(s) {
        of(&menu)
    } else if let Some(prompt) = permission(s) {
        of(&prompt.menu)
    } else if let Some(list) = rewind_list(s) {
        (list.entries, Some(list.highlight))
    } else if let Some(actions) = rewind_actions(s) {
        (actions.choices, actions.highlight)
    } else if let Some(menu) = panel(s).and_then(|p| p.menu) {
        of(&menu)
    } else {
        menu(s).map_or((Vec::new(), None), |menu| of(&menu))
    }
}

fn title(s: &Screen) -> String {
    if let Some(list) = blocked(s) {
        list.note
    } else if let Some(menu) = plan(s) {
        menu.above_box(4).last().map(|q| (*q).to_owned()).unwrap_or_default()
    } else if let Some(prompt) = permission(s) {
        prompt.question
    } else if let Some(actions) = rewind_actions(s) {
        actions.quoted
    } else {
        panel(s).map(|p| p.title).unwrap_or_default()
    }
}

/// What the readers make of `key` on this screen; for the keys that ask whether a text shows,
/// `want` itself when it does.
fn fact(s: &Screen, key: &str, want: &str) -> String {
    let joined = |rows: Vec<String>| if rows.is_empty() { NONE.to_owned() } else { rows.join(" | ") };
    let pick = |i: Option<usize>| i.and_then(|i| choices(s).0.get(i).cloned()).unwrap_or_else(|| NONE.to_owned());
    let shown = |shows: bool, what: &str| if shows { want.to_owned() } else { format!("not shown ({what})") };
    match key {
        "kind" => kind(s).to_owned(),
        "input" => screen::prompt(s).unwrap_or_else(|| NONE.to_owned()),
        "send" => yes(screen::idle_slash_prompt(s, true)),
        "working" => yes(screen::working(s)),
        "queue" => yes(screen::send_now_offered(s)),
        "shell" => crate::view::chat::shell::shell_input(s).unwrap_or_else(|| NONE.to_owned()),
        "attention" => yes(crate::attention::screen_permission_prompt(s)),
        "mode" => mode(s).unwrap_or(NONE).to_owned(),
        // Claude Code's own Ultracode as the chip reads it, and as the newest reply near the input
        // says it (`/effort ultracode`'s "Ultracode on (this session only): …").
        "ultracode" => ultracode(s).map_or(NONE, |on| if on { "on" } else { "off" }).to_owned(),
        // The `/effort` panel as Chat drives it for this session only, and the reply to `s`.
        "effort-at" => effort_panel(s).map_or(NONE, |p| crate::view::chat::commands::EFFORT[p.at]).to_owned(),
        "this-session" => yes(effort_panel(s).is_some_and(|p| p.session_key)),
        "effort-reply" => crate::view::chat::submission::local_reports(s)
            .iter()
            .rev()
            .find_map(|(_, line)| {
                let level = line.strip_prefix("Set effort level to ")?.split([' ', ':']).next()?;
                Some(if line.contains("(this session only)") {
                    format!("{level} this session")
                } else {
                    format!("{level} saved")
                })
            })
            .unwrap_or_else(|| NONE.to_owned()),
        "replied" => crate::view::chat::submission::local_reports(s)
            .iter()
            .rev()
            .find_map(|(_, line)| crate::view::chat::submission::reported_ultracode(line))
            .map_or(NONE, |on| if on { "on" } else { "off" })
            .to_owned(),
        "title" => title(s),
        "choices" => joined(choices(s).0),
        "count" => choices(s).0.len().to_string(),
        "highlight" => pick(choices(s).1),
        "body" => joined(blocked(s).map(|b| b.detail).or_else(|| permission(s).map(|p| p.body)).unwrap_or_default()),
        "marks" => joined(
            blocked(s).map(|b| b.marks.iter().map(|m| format!("{m:?}").to_lowercase()).collect()).unwrap_or_default(),
        ),
        "pending" => blocked(s).and_then(|b| b.pending).unwrap_or_else(|| NONE.to_owned()),
        "esc-does" => blocked(s).map(|b| b.esc).unwrap_or_else(|| NONE.to_owned()),
        "request" => joined(permission(s).and_then(|p| permission_rows(s, &p)).unwrap_or_default()),
        "warning" => joined(
            permission(s)
                .and_then(|p| permission_rows(s, &p))
                .and_then(|rows| warning(&rows).map(|at| rows[at].to_vec()))
                .unwrap_or_default(),
        ),
        "tell" => pick(permission(s).and_then(|p| p.tell)),
        "keep" => pick(plan(s).and_then(|menu| plan_keep(&menu))),
        "notes" => joined(panel(s).map(|p| p.notes).unwrap_or_default()),
        "rows" => joined(panel(s).map(|p| p.rows).unwrap_or_default()),
        "esc" => yes(panel(s).is_some_and(|p| p.esc)),
        "answers" => {
            joined(review(s).map(|r| r.answers.iter().map(|(q, a)| format!("{q} = {a}")).collect()).unwrap_or_default())
        }
        "answer" => {
            let menu = walk_menu(s);
            let at = menu.as_ref().and_then(Menu::highlight);
            let shows =
                menu.as_ref().zip(at).is_some_and(|(m, i)| crate::view::chat::question::entry_shows(m, i, want));
            let row =
                menu.zip(at).map(|(m, i)| m.entries[i].text.clone()).unwrap_or_else(|| "no highlighted row".into());
            shown(shows, &row)
        }
        "lines" => shown(screen::shows_lines(s, want), "the input's rows do not read it"),
        "shows" | "hides" => {
            let all: String = (0..s.rows()).map(|r| s.row_text(r) + "\n").collect();
            let wrong: Vec<&str> =
                want.split(" | ").filter(|part| all.contains(part.trim()) != (key == "shows")).collect();
            match (wrong.is_empty(), key) {
                (true, _) => want.to_owned(),
                (false, "shows") => format!("not shown: {}", wrong.join(" | ")),
                _ => format!("shown: {}", wrong.join(" | ")),
            }
        }
        "dialog" => {
            let read = dialogs_read(s);
            if read.is_empty() { "none".to_owned() } else { read.join(", ") }
        }
        // Any one of the parts: an entry `/config` may not list in the recorded context.
        "shows-any" => {
            let all: String = (0..s.rows()).map(|r| s.row_text(r) + "\n").collect();
            if want.split(" | ").any(|part| all.contains(part.trim())) {
                want.to_owned()
            } else {
                format!("none shown: {want}")
            }
        }
        "wrapped" => shown(screen::shows_wrapped(s, want), "the input's rows do not read it"),
        "card" => card_first(s),
        "agents" => agent_list(s).map_or(NONE.to_owned(), |list| {
            let keys = match list.keys {
                ListKeys::Input => "input",
                ListKeys::Select => "select",
                ListKeys::Stop => "stop",
                ListKeys::Clear => "clear",
            };
            match list.highlight.and_then(|h| list.rows.get(h)) {
                Some(row) if row.name == "main" => format!("{keys} · main"),
                Some(row) => format!("{keys} · {} {}", row.name, row.description),
                None => keys.to_owned(),
            }
        }),
        "viewing" => viewing_agent(s).unwrap_or_else(|| NONE.to_owned()),
        "side" => yes(side_box(s).is_some()),
        "sent" => {
            let typed = screen::prompt(s).as_deref() == Some(want) || screen::shows_wrapped(s, want);
            shown(typed || screen::shows_lines(s, want), "the input's rows do not read it")
        }
        _ => format!("unknown key {key}"),
    }
}

/// `text` matches one of the patterns ` || ` separates (see [`matches_one`]).
fn matches(pattern: &str, text: &str) -> bool {
    pattern.split(" || ").any(|one| matches_one(one, text))
}

/// `text` matches `pattern`, where `*` is any text; blanks are collapsed on both sides.
fn matches_one(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (collapse(pattern), collapse(text));
    let parts: Vec<&str> = pattern.split('*').collect();
    let Some((first, rest)) = parts.split_first() else { return false };
    let Some(mut left) = text.strip_prefix(first) else { return false };
    let Some((last, middle)) = rest.split_last() else { return left.is_empty() };
    for part in middle {
        let Some(at) = left.find(part) else { return false };
        left = &left[at + part.len()..];
    }
    left.ends_with(last)
}

/// An expectation file's sections in order: each state with its `key = value` lines.
fn sections(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push((name.trim().to_owned(), Vec::new()));
        } else {
            let (key, value) = line.split_once('=').unwrap_or_else(|| panic!("`key = value` expected: {line}"));
            let section = out.last_mut().unwrap_or_else(|| panic!("a [state] line before: {line}"));
            section.1.push((key.trim().to_owned(), value.trim().replace("\\n", "\n")));
        }
    }
    out
}

/// The first row the terminal card shows, and whether it starts at a bullet (see the module).
fn card_first(s: &Screen) -> String {
    use crate::view::chat::terminal_card;
    let rows = terminal_card::rows(s);
    if rows.is_empty() {
        return NONE.to_owned();
    }
    let text = s.row_text(rows.start);
    let rest = text.strip_prefix(|c| terminal_card::BULLETS.contains(&c)).unwrap_or(&text).trim();
    if !terminal_card::starts(s, rows.start) {
        format!("top: {}", text.trim())
    } else if terminal_card::call_shape(rest) {
        format!("call: {rest}")
    } else {
        format!("bullet: {rest}")
    }
}

/// The output has a colour code: an SGR sequence that sets a foreground or background colour.
fn coloured(ansi: &str) -> bool {
    ansi.split('\u{1b}').skip(1).filter_map(|rest| rest.strip_prefix('[')).any(|rest| {
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == ';' || c == ':')).unwrap_or(rest.len());
        rest[end..].starts_with('m')
            && rest[..end]
                .split([';', ':'])
                .filter_map(|p| p.parse::<u16>().ok())
                .any(|p| matches!(p, 30..=38 | 40..=48 | 90..=97 | 100..=107))
    })
}

/// What the app's transcript reader makes of a transcript copy.
fn transcript_fact(path: &Path, key: &str) -> String {
    use claude_switch_core::transcript::{ChatPhase, ItemKind, Reader, ToolCard};
    let Ok(mut reader) = Reader::open(path, 64 << 20) else { return "the transcript does not read".to_owned() };
    let items: Vec<_> = reader.items().map(|(id, item)| (id, item.clone())).collect();
    let joined = |parts: Vec<String>| if parts.is_empty() { NONE.to_owned() } else { parts.join(" | ") };
    match key {
        "prompts" => joined(
            items
                .iter()
                .filter_map(|(_, item)| match &item.kind {
                    ItemKind::Prompt { text, pictures, synthetic: false, queued, .. } => {
                        let mut line = text.replace('\n', " ");
                        if *queued {
                            line.push_str(" (during a turn)");
                        }
                        if !pictures.is_empty() {
                            line.push_str(&format!(" [{} pictures]", pictures.len()));
                        }
                        Some(line)
                    }
                    _ => None,
                })
                .collect(),
        ),
        "pictures" => {
            let pictures: Vec<_> = items
                .iter()
                .flat_map(|(_, item)| match &item.kind {
                    ItemKind::Prompt { pictures, queued: true, .. } => pictures.clone(),
                    _ => Vec::new(),
                })
                .collect();
            if pictures.is_empty() {
                "none".to_owned()
            } else {
                yes(pictures.iter().all(|p| reader.load_picture(p).is_ok_and(|bytes| !bytes.is_empty())))
            }
        }
        "turn" => {
            let at = reader.chat().prompt;
            items
                .iter()
                .find_map(|(id, item)| match &item.kind {
                    ItemKind::Prompt { text, .. } if Some(id.offset) == at => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| NONE.to_owned())
        }
        "answers" => joined(
            items
                .iter()
                .filter_map(|(_, item)| match &item.kind {
                    ItemKind::Assistant { markdown, .. } => Some(markdown.trim().replace('\n', " ")),
                    _ => None,
                })
                .collect(),
        ),
        "phase" => match reader.chat().latest {
            Some((_, ChatPhase::Active)) => "active",
            Some((_, ChatPhase::EndTurn)) => "end-turn",
            Some((_, ChatPhase::Unknown)) => "unknown",
            None => NONE,
        }
        .to_owned(),
        "outputs" => joined(
            items
                .iter()
                .filter_map(|(_, item)| match &item.kind {
                    ItemKind::Tool { name, card: Some(ToolCard::Output { ansi, .. }), .. } => {
                        let colours = ansi.as_deref().is_some_and(coloured);
                        Some(format!("{name}: {}", if colours { "colours" } else { "plain" }))
                    }
                    _ => None,
                })
                .collect(),
        ),
        // The task list Chat shows for the transcript (its Tasks page).
        "tasks" => joined(
            reader
                .tasks()
                .iter()
                .map(|t| {
                    let from = if t.rewound { ", from a rewound turn" } else { "" };
                    format!("{} ({:?}{from})", t.content, t.status)
                })
                .collect(),
        ),
        // Its agents (`agentcopy` keeps the `subagents` folder beside the copy) and their ends.
        "agents" => joined(
            reader
                .subagents()
                .map(|a| {
                    let end = a.end.map_or(NONE.to_owned(), |(end, source)| format!("{end:?} from {source:?}"));
                    format!(
                        "{}: {}: {end}",
                        a.agent_type.as_deref().unwrap_or(NONE),
                        a.description.as_deref().unwrap_or(NONE)
                    )
                })
                .collect(),
        ),
        // The prompts of each agent's own transcript, the agent's task first.
        "agent-prompts" => {
            let ids: Vec<String> = reader.subagents().map(|a| a.id.clone()).collect();
            joined(
                ids.iter()
                    .filter_map(|id| reader.open_subagent(id, 64 << 20).ok())
                    .flat_map(|agent| {
                        agent
                            .items()
                            .filter_map(|(_, item)| match &item.kind {
                                ItemKind::Prompt { text, .. } => Some(text.replace('\n', " ")),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect(),
            )
        }
        "asked" => joined(
            items
                .iter()
                .filter_map(|(_, item)| match &item.kind {
                    ItemKind::Tool { name, state, card, .. } if name == "AskUserQuestion" => {
                        let state = format!("{state:?}").to_lowercase();
                        Some(match card {
                            Some(ToolCard::Questions(questions)) => {
                                let headers: Vec<&str> = questions.iter().map(|q| q.header.as_str()).collect();
                                let previews =
                                    questions.iter().flat_map(|q| &q.options).filter(|o| !o.preview.is_empty()).count();
                                let multi = questions.iter().filter(|q| q.multi_select).count();
                                format!("{} ({previews} previews, {multi} multi-select, {state})", headers.join(" · "))
                            }
                            _ => format!("unread input ({state})"),
                        })
                    }
                    _ => None,
                })
                .collect(),
        ),
        "thinking" => {
            let mut seen: Vec<String> = Vec::new();
            for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else { continue };
                let thinking = value["message"]["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "thinking"));
                if value["type"] == "assistant" && thinking {
                    let display = value["thinkingDisplay"].as_str().unwrap_or("(none)").to_owned();
                    if !seen.contains(&display) {
                        seen.push(display);
                    }
                }
            }
            joined(seen)
        }
        _ => format!("unknown key {key}"),
    }
}

/// What a branch's print-mode answer says: `resumed`, `words`.
fn branch_fact(json: &Path, key: &str) -> String {
    let id = std::fs::read_to_string(json.with_extension("id")).unwrap_or_default();
    let Ok(text) = std::fs::read_to_string(json) else { return "no answer".to_owned() };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return format!("not JSON: {}", text.chars().take(200).collect::<String>());
    };
    match key {
        "resumed" => yes(value["is_error"] == false && value["session_id"].as_str() == Some(id.trim())),
        "words" => {
            let answer = value["result"].as_str().unwrap_or_default().to_lowercase();
            let words: Vec<&str> = ["alpha", "bravo", "charlie"].into_iter().filter(|w| answer.contains(w)).collect();
            if words.is_empty() { NONE.to_owned() } else { words.join(", ") }
        }
        _ => format!("unknown key {key}"),
    }
}

/// The keys of a live record (`live`): see the module's notes.
const LIVE_KEYS: [&str; 5] = ["session", "continued-in", "forks", "prompts", "fork-prompts"];

/// What a live record (`live`, `<state>.live.json` beside `<state>.transcripts/`) says, compared
/// with the first one the script wrote (`before.live.json`).
fn live_fact(live: &Path, key: &str) -> String {
    use claude_switch_core::transcript::Reader;
    let read = |path: &Path| {
        std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    };
    let id = |path: &Path| read(path).and_then(|v| v["record"]["sessionId"].as_str().map(str::to_owned));
    let folder = live.parent().unwrap_or(Path::new("."));
    let name = live.file_name().unwrap_or_default().to_string_lossy();
    let transcripts = folder.join(format!("{}.transcripts", name.trim_end_matches(".live.json")));
    let now = id(live);
    let Some(before) = id(&folder.join("before.live.json")) else { return "no record before".to_owned() };
    let transcript = |id: &str| transcripts.join(format!("{id}.jsonl"));
    // The session the earlier transcript says the conversation went on in, as Chat reads it.
    let continued = Reader::open(transcript(&before), 64 << 20).ok().and_then(|reader| reader.chat().continued_in);
    // Sessions derived from the earlier one (Claude Code's `derived-from`), with how.
    let derived: Vec<(String, String)> = std::fs::read_dir(&transcripts)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let text = std::fs::read_to_string(&path).ok()?;
            let via = text.lines().find_map(|line| {
                let value = serde_json::from_str::<serde_json::Value>(line).ok()?;
                (value["type"] == "derived-from").then_some(())?;
                value["sessions"].as_array()?.iter().find_map(|s| {
                    s["id"]
                        .as_str()
                        .is_some_and(|id| id.eq_ignore_ascii_case(&before))
                        .then(|| s["via"].as_str().unwrap_or("?").to_owned())
                })
            })?;
            Some((path.file_stem()?.to_string_lossy().into_owned(), via))
        })
        .collect();
    match key {
        "session" => match now.as_deref() {
            None => "none".to_owned(),
            Some(now) if now.eq_ignore_ascii_case(&before) => "same".to_owned(),
            Some(now) if continued.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(now)) => "continued".to_owned(),
            Some(_) => "new".to_owned(),
        },
        "continued-in" => yes(continued.is_some()),
        "forks" => {
            let mut vias: Vec<String> = derived.iter().map(|(_, via)| via.clone()).collect();
            vias.sort();
            if vias.is_empty() { NONE.to_owned() } else { vias.join(" | ") }
        }
        "prompts" => now.map_or_else(|| "no record".to_owned(), |id| transcript_fact(&transcript(&id), "prompts")),
        "fork-prompts" => match derived.as_slice() {
            [(id, _)] => transcript_fact(&transcript(id), "prompts"),
            other => format!("{} derived sessions", other.len()),
        },
        _ => format!("unknown key {key}"),
    }
}

/// What Claude Code keeps for a session's tasks (`taskfiles`, `<state>.tasks/`): `holds` (the value
/// itself when some file there contains it, else `not found`) and `lacks` (the value itself when no
/// file contains it, else `found`).
fn task_files_fact(dir: &Path, key: &str, want: &str) -> String {
    fn texts(dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                texts(&path, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                out.push(text);
            }
        }
    }
    let mut all = Vec::new();
    texts(dir, &mut all);
    let found = all.iter().any(|text| text.contains(want));
    match key {
        "holds" => {
            if found {
                want.to_owned()
            } else {
                "not found".to_owned()
            }
        }
        "lacks" => {
            if found {
                "found".to_owned()
            } else {
                want.to_owned()
            }
        }
        _ => format!("unknown key {key}"),
    }
}

/// The memory folder as `memfiles` copied it (`<state>.memory/`): `files` (the names of its files,
/// sorted, ` | ` between, `-` for none), and `holds` and `lacks` as [`task_files_fact`].
fn memory_files_fact(dir: &Path, key: &str, want: &str) -> String {
    fn names(dir: &Path, under: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
            let name = format!("{under}{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                names(&entry.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }
    match key {
        "files" => {
            let mut all = Vec::new();
            names(dir, "", &mut all);
            all.sort();
            if all.is_empty() { NONE.to_owned() } else { all.join(" | ") }
        }
        _ => task_files_fact(dir, key, want),
    }
}

/// Whether `claude --help` lists every flag in `want`.
fn help_fact(help: &Path, key: &str, want: &str) -> String {
    let text = std::fs::read_to_string(help).unwrap_or_default();
    match key {
        "flags" => {
            let missing: Vec<&str> = want.split_whitespace().filter(|flag| !text.contains(flag)).collect();
            if missing.is_empty() { want.to_owned() } else { format!("missing {}", missing.join(" ")) }
        }
        _ => format!("unknown key {key}"),
    }
}

/// `other` itself when the snapshot `other` in `folder` has the same rows as `screen` down to the
/// input box's bottom rule.
fn activity_as(folder: &Path, screen: &Screen, other: &str) -> String {
    let Ok(text) = std::fs::read_to_string(folder.join(format!("{other}.ansi"))) else {
        return format!("no snapshot {other}");
    };
    let theirs = screen::activity_digest(&recorded(&text.replace("\r\n", "\n")));
    if theirs == screen::activity_digest(screen) {
        other.to_owned()
    } else {
        format!("other rows than {other} down to the input's bottom rule")
    }
}

/// What a state's file says for a key, given the expected value.
type Reads = dyn Fn(&str, &str) -> String;

/// One state's result: the keys that did not match, each with what was expected and read. The
/// state is a snapshot (`<state>.ansi`) or a file the script wrote instead (see the module).
fn check(folder: &Path, state: &str, wanted: &[(String, String)]) -> Result<Vec<(String, String, String)>, String> {
    let file = |extension: &str| Some(folder.join(format!("{state}.{extension}"))).filter(|p| p.is_file());
    // A state can have a screen and a live record (`snap` and `live` under one name): the live
    // record's keys are read from it, the others from the screen.
    let live = file("live.json");
    let read: Box<Reads> = if let Some(path) = file("ansi") {
        let text = std::fs::read_to_string(&path).map_err(|_| "no recording".to_owned())?;
        let screen = recorded(&text.replace("\r\n", "\n"));
        // Chat reads a question without the preview box beside its choices; what shows on the
        // screen is the screen's.
        let view = question_view(&screen).into_owned();
        let folder = folder.to_owned();
        Box::new(move |key, want| match key {
            "activity" => activity_as(&folder, &screen, want),
            "shows" | "hides" | "shows-any" | "side" => fact(&screen, key, want),
            _ => fact(&view, key, want),
        })
    } else if let Some(path) = live.clone() {
        Box::new(move |key, _| live_fact(&path, key))
    } else if let Some(path) = file("jsonl") {
        Box::new(move |key, _| transcript_fact(&path, key))
    } else if let Some(path) = file("json") {
        Box::new(move |key, _| branch_fact(&path, key))
    } else if let Some(path) = file("help.txt") {
        Box::new(move |key, want| help_fact(&path, key, want))
    } else if let Some(dir) = Some(folder.join(format!("{state}.tasks"))).filter(|p| p.is_dir()) {
        Box::new(move |key, want| task_files_fact(&dir, key, want))
    } else if let Some(dir) = Some(folder.join(format!("{state}.memory"))).filter(|p| p.is_dir()) {
        Box::new(move |key, want| memory_files_fact(&dir, key, want))
    } else {
        return Err("no recording".to_owned());
    };
    Ok(wanted
        .iter()
        .filter_map(|(key, want)| {
            let got = match &live {
                Some(path) if LIVE_KEYS.contains(&key.as_str()) => live_fact(path, key),
                _ => read(key, want),
            };
            (!matches(want, &got)).then(|| (key.clone(), want.clone(), got))
        })
        .collect())
}

/// For `recorder compat`'s `handover`: a handover that starts with `CS_HANDOVER_TEXT`, long enough
/// to be read from its file, written to `CS_HANDOVER_DIR`, and the arguments the app gives a new
/// handover session for it (`compact_open::first_args`), as JSON to `CS_HANDOVER_OUT`.
#[test]
#[ignore = "a tool for recorder compat: writes a handover file and its session's arguments"]
fn cli_handover_args() {
    let dir = std::path::PathBuf::from(std::env::var("CS_HANDOVER_DIR").expect("CS_HANDOVER_DIR"));
    let mut text = format!("{}\n\n", std::env::var("CS_HANDOVER_TEXT").expect("CS_HANDOVER_TEXT"));
    for n in 1.. {
        if crate::compact_open::uses_file(&text) {
            break;
        }
        text.push_str(&format!("Background note {n}: nothing in it is a task.\n"));
    }
    std::fs::create_dir_all(&dir).expect("the handover folder");
    let saved = dir.join("handover.md");
    std::fs::write(&saved, &text).expect("the handover file");
    let id = crate::compact_open::session_id().expect("a new id");
    let args = crate::compact_open::first_args(&id, &text, &saved).expect("the arguments");
    let out = std::env::var("CS_HANDOVER_OUT").expect("CS_HANDOVER_OUT");
    std::fs::write(out, serde_json::to_string(&args).unwrap()).expect("the arguments' file");
}

/// For `recorder compat`'s `#: memory-root`: where Claude Switch tells a session of the account
/// with the CLI folder `CS_MEMORY_CONFIG` its memory is (`core::share::linked_memory_root`, beside
/// the first account's `.claude` in the user's folder), as JSON to `CS_MEMORY_OUT`: `{"root": …}`,
/// `null` when it says nothing (the first account, an account with a `projects` folder of its own).
#[test]
#[ignore = "a tool for recorder compat: says where a linked account's memory is"]
fn cli_memory_root() {
    let config = std::path::PathBuf::from(std::env::var_os("CS_MEMORY_CONFIG").expect("CS_MEMORY_CONFIG"));
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).expect("the user's folder");
    let primary = std::path::PathBuf::from(home).join(".claude");
    let root = claude_switch_core::share::linked_memory_root(&primary, &config);
    let answer = serde_json::json!({"root": root.as_deref().and_then(Path::to_str)});
    std::fs::write(std::env::var_os("CS_MEMORY_OUT").expect("CS_MEMORY_OUT"), answer.to_string()).expect("the answer");
}

/// For `recorder compat`'s `branch`: writes a branch of the transcript `CS_BRANCH_SOURCE` with the
/// app's own code, as Branch under a message does: `CS_BRANCH_AT` is `prompt TEXT` or
/// `answer TEXT` (the first prompt, or the last answer, whose text contains TEXT), cut where the
/// app cuts (`view::model::branch_cut`); the new id goes to `CS_BRANCH_OUT`.
#[test]
#[ignore = "a tool for recorder compat: writes a transcript copy"]
fn cli_branch_write() {
    use claude_switch_core::branch::write;
    use claude_switch_core::transcript::{ItemKind, Reader};
    let source = std::path::PathBuf::from(std::env::var("CS_BRANCH_SOURCE").expect("CS_BRANCH_SOURCE"));
    let at = std::env::var("CS_BRANCH_AT").expect("CS_BRANCH_AT");
    let (kind, text) = at.split_once(' ').expect("prompt TEXT or answer TEXT");
    let text = text.to_lowercase();
    let reader = Reader::open(&source, 64 << 20).expect("the transcript");
    let items: std::collections::BTreeMap<_, _> = reader.items().map(|(id, item)| (id, item.clone())).collect();
    let found = |(id, item): (&claude_switch_core::transcript::ItemId, &claude_switch_core::transcript::Item)| {
        let shown = match (&item.kind, kind) {
            (ItemKind::Prompt { text, .. }, "prompt") => text,
            (ItemKind::Assistant { markdown, .. }, "answer") => markdown,
            _ => return None,
        };
        shown.to_lowercase().contains(&text).then_some(*id)
    };
    let item = if kind == "prompt" { items.iter().find_map(found) } else { items.iter().rev().find_map(found) };
    let item = item.expect("a message with the text");
    let cut = crate::view::model::branch_cut(&items, &reader.chat(), item).expect("a place a branch can be made");
    let old = source.file_stem().unwrap().to_string_lossy().into_owned();
    let new = crate::compact_open::session_id().expect("a new id");
    write(&source, &old, &new, cut).expect("the copy");
    std::fs::write(std::env::var("CS_BRANCH_OUT").expect("CS_BRANCH_OUT"), &new).expect("the id");
}

#[test]
#[ignore = "a tool: checks the recordings in CS_COMPAT_RECORDINGS against the expectations"]
fn cli_compat() {
    let recordings = std::path::PathBuf::from(std::env::var("CS_COMPAT_RECORDINGS").expect("CS_COMPAT_RECORDINGS"));
    // The repository's own expectations unless another folder is named.
    let expect = std::env::var("CS_COMPAT_EXPECT")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/screen-recorder/expect").to_owned());
    let expect = std::path::PathBuf::from(expect);
    let only: Vec<String> = std::env::var("CS_COMPAT_ONLY")
        .map(|names| names.split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect())
        .unwrap_or_default();
    let mut files: Vec<_> = std::fs::read_dir(&expect)
        .expect("the expectations folder")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "expect"))
        .collect();
    files.sort();
    let (mut states, mut bad) = (Vec::new(), 0);
    for file in files {
        let script = file.file_stem().unwrap().to_string_lossy().into_owned();
        if !only.is_empty() && !only.contains(&script) {
            continue;
        }
        for (state, wanted) in sections(&std::fs::read_to_string(&file).unwrap()) {
            let name = format!("{script}/{state}");
            let result = check(&recordings.join(&script), &state, &wanted);
            let (word, diffs) = match &result {
                Ok(diffs) if diffs.is_empty() => ("ok", Vec::new()),
                Ok(diffs) => ("mismatch", diffs.clone()),
                Err(why) => ("missing", vec![("recording".to_owned(), "a snapshot".to_owned(), why.clone())]),
            };
            match word {
                "ok" => println!("ok        {name}"),
                _ => {
                    bad += 1;
                    for (key, want, got) in &diffs {
                        println!("{:9} {name}  {key}: expected {want:?}, got {got:?}", word.to_uppercase());
                    }
                }
            }
            let diffs: Vec<_> = diffs
                .iter()
                .map(|(key, want, got)| serde_json::json!({ "key": key, "expected": want, "got": got }))
                .collect();
            states.push(serde_json::json!({ "script": script, "state": state, "result": word, "diffs": diffs }));
        }
    }
    let checked = states.len();
    println!("{} of {checked} states as expected", checked - bad);
    if let Ok(path) = std::env::var("CS_COMPAT_SUMMARY") {
        let summary = serde_json::json!({ "checked": checked, "mismatched": bad, "states": states });
        std::fs::write(path, serde_json::to_string_pretty(&summary).unwrap()).expect("write the summary");
    }
    assert!(checked > 0, "no expectations for {only:?} in {}", expect.display());
    assert_eq!(bad, 0, "{bad} of {checked} states do not read as expected");
}

/// Prints what the readers make of every recording under `CS_COMPAT_RECORDINGS`, in the form of
/// an expectation file: the start of a new one, and a look at what changed after an update.
/// `cargo test -p claude-switch compat_facts -- --ignored --nocapture`
#[test]
#[ignore = "a tool: prints the facts of the recordings in CS_COMPAT_RECORDINGS"]
fn compat_facts() {
    const KEYS: [&str; 22] = [
        "kind",
        "agents",
        "viewing",
        "input",
        "send",
        "working",
        "attention",
        "mode",
        "title",
        "choices",
        "count",
        "highlight",
        "body",
        "request",
        "tell",
        "keep",
        "notes",
        "rows",
        "answers",
        "marks",
        "pending",
        "esc-does",
    ];
    let recordings = std::path::PathBuf::from(std::env::var("CS_COMPAT_RECORDINGS").expect("CS_COMPAT_RECORDINGS"));
    let mut files: Vec<_> = std::fs::read_dir(&recordings)
        .expect("the recordings folder")
        .flat_map(|e| {
            let path = e.unwrap().path();
            if path.is_dir() {
                std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()).collect()
            } else {
                vec![path]
            }
        })
        .filter(|p| p.extension().is_some_and(|e| e == "ansi"))
        .collect();
    files.sort();
    for file in files {
        let screen = recorded(&std::fs::read_to_string(&file).unwrap().replace("\r\n", "\n"));
        println!("\n# {}\n[{}]", file.display(), file.file_stem().unwrap().to_string_lossy());
        for key in KEYS {
            let got = fact(&screen, key, "");
            if !matches!(got.as_str(), NONE | "" | "no" | "0") || matches!(key, "kind" | "input" | "send") {
                println!("{key} = {got}");
            }
        }
    }
}

/// The recorder keeps a failed try beside the script's folder (`<script>.try1`); the check reads
/// only `<script>/`, so a passing kept try never makes a missing or failing final try pass.
#[test]
fn a_kept_try_does_not_stand_in_for_the_scripts_own_recording() {
    let dir = crate::testing::unique("cs-compat-kept-try");
    let task = |folder: &str, subject: &str| {
        let tasks = dir.join(folder).join("state.tasks").join("tasks").join("abc");
        std::fs::create_dir_all(&tasks).unwrap();
        std::fs::write(tasks.join("1.json"), format!(r#"{{"id":"1","subject":"{subject}"}}"#)).unwrap();
    };
    let wanted = vec![("holds".to_owned(), "rewound-task-bravo".to_owned())];
    task("rewind-task.try1", "rewound-task-bravo");
    assert_eq!(check(&dir.join("rewind-task.try1"), "state", &wanted), Ok(vec![]), "the kept try passes");
    assert_ne!(check(&dir.join("rewind-task"), "state", &wanted), Ok(vec![]), "a missing recording is not passed");
    task("rewind-task", "something else");
    let failed = check(&dir.join("rewind-task"), "state", &wanted).unwrap();
    assert_eq!(failed.len(), 1, "a failing recording still fails: {failed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn task_files_and_a_transcripts_tasks_read_as_the_rewind_task_script_checks() {
    let dir = crate::testing::unique("cs-compat-tasks");
    let tasks = dir.join("state.tasks").join("tasks").join("abc");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(tasks.join("1.json"), r#"{"id":"1","subject":"rewound-task-bravo"}"#).unwrap();
    let wanted = |key: &str, want: &str| vec![(key.to_owned(), want.to_owned())];
    assert_eq!(check(&dir, "state", &wanted("holds", "rewound-task-bravo")), Ok(vec![]));
    let lacks = check(&dir, "state", &wanted("lacks", "rewound-task-bravo")).unwrap();
    assert_eq!(lacks[0].2, "found");
    assert_eq!(check(&dir, "state", &wanted("lacks", "something else")), Ok(vec![]));
    // A transcript copy's task list, as Chat's Tasks page reads it.
    let call = serde_json::json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"TaskCreate",
        "input":{"subject":"rewound-task-bravo","description":"d"}}]}});
    let result = serde_json::json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1",
        "content":"Task #1 created successfully: rewound-task-bravo"}]},"toolUseResult":{"task":{"id":"1","subject":"rewound-task-bravo"}}});
    std::fs::write(
        dir.join("copy.jsonl"),
        format!(
            "{call}
{result}
"
        ),
    )
    .unwrap();
    assert_eq!(transcript_fact(&dir.join("copy.jsonl"), "tasks"), "rewound-task-bravo (Pending)");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_memory_folder_reads_as_the_memory_write_script_checks() {
    let dir = crate::testing::unique("cs-compat-memory");
    let memory = dir.join("files.memory");
    std::fs::create_dir_all(&memory).unwrap();
    let wanted = |key: &str, want: &str| vec![(key.to_owned(), want.to_owned())];
    // Nothing written where Claude Code was told: both keys say so.
    assert_eq!(check(&dir, "files", &wanted("files", "*compat-note.md*")).unwrap()[0].2, "-");
    assert_eq!(check(&dir, "files", &wanted("holds", "compat ok")).unwrap()[0].2, "not found");
    std::fs::write(memory.join("compat-note.md"), "---\nname: note\n---\ncompat ok\n").unwrap();
    std::fs::write(memory.join("MEMORY.md"), "- [note](compat-note.md)\n").unwrap();
    assert_eq!(check(&dir, "files", &wanted("files", "*compat-note.md*")), Ok(vec![]));
    assert_eq!(check(&dir, "files", &wanted("files", "MEMORY.md | compat-note.md")), Ok(vec![]));
    assert_eq!(check(&dir, "files", &wanted("holds", "compat ok")), Ok(vec![]));
    // The script's own expectations, read as the check reads them.
    let expect = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/screen-recorder/expect/memory-write.expect");
    let sections = sections(&std::fs::read_to_string(expect).expect("the expectations"));
    let files = &sections.iter().find(|(name, _)| name == "files").expect("[files]").1;
    assert_eq!(check(&dir, "files", files), Ok(vec![]));
    let saved = &sections.iter().find(|(name, _)| name == "saved").expect("[saved]").1;
    assert!(saved.contains(&("kind".to_owned(), "idle".to_owned())), "a prompt is a mismatch: {saved:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Snapshots kept as fixtures from Claude Code 2.1.336's `recorder compat` run (2026-12-04), each
/// with its script and state.
const RECORDED_336: [(&str, &str, &str); 10] = [
    ("queued", "sent", include_str!("../fixtures/queued_sent.ansi")),
    ("queued-esc", "waiting", include_str!("../fixtures/queued_esc_waiting.ansi")),
    ("queued-now", "waiting", include_str!("../fixtures/queued_now_waiting.ansi")),
    ("queued-text", "one_sent", include_str!("../fixtures/queued_text_one_sent.ansi")),
    ("queued-text", "two_sent", include_str!("../fixtures/queued_text_two_sent.ansi")),
    ("queued-text", "long_sent", include_str!("../fixtures/queued_text_long_sent.ansi")),
    ("symlink-write", "write", include_str!("../fixtures/symlink_write.ansi")),
    ("symlink-write", "short", include_str!("../fixtures/symlink_short.ansi")),
    ("symlink-write", "regrown", include_str!("../fixtures/symlink_regrown.ansi")),
    ("symlink-write", "declined", include_str!("../fixtures/symlink_declined.ansi")),
];

/// CI recording of Claude Code 2.1.341's `/permissions` › Recently blocked list (`blocked/aborted.ansi`):
/// auto mode blocked the call and the list opened with lower-case hints (`enter to approve · esc to
/// close`), stopping only on the recorder's old case-sensitive wait.
const RECORDED_341: [(&str, &str, &str); 1] =
    [("blocked", "list", include_str!("../fixtures/cc341_blocked_list.ansi"))];

/// Snapshots of Claude Code 2.1.346 (2026-12-12, Linux, the recorder's own scripts), each with its
/// script and state. From 2.1.341 on Claude Code writes its footers' hints in lower case ("tab to
/// amend · esc to cancel", "enter to continue · esc to cancel", "tab to toggle") and adds "Yes, and
/// switch to auto mode" to a permission prompt. Claude Code drew these itself; the model's replies
/// came from a local stand-in for the API that answers each script's prompt with the call it asks
/// for (the daily check's own recordings could not be downloaded where these were made).
const RECORDED_346: [(&str, &str, &str); 9] = [
    ("permission", "bash", include_str!("../fixtures/cc346_perm_bash.ansi")),
    ("permission", "write", include_str!("../fixtures/cc346_perm_write.ansi")),
    ("agent", "prompt", include_str!("../fixtures/cc346_perm_agent.ansi")),
    ("two", "second", include_str!("../fixtures/cc346_two_second.ansi")),
    ("symlink-write", "write", include_str!("../fixtures/cc346_symlink_write.ansi")),
    ("idle", "rewind", include_str!("../fixtures/cc346_rewind_list.ansi")),
    ("rewind-send", "up", include_str!("../fixtures/cc346_rewind_up.ansi")),
    ("question", "asked", include_str!("../fixtures/cc346_ask_single.ansi")),
    ("effort-ultracode", "panel_on", include_str!("../fixtures/cc346_effort_panel_on.ansi")),
];

const RECORDED_351: [(&str, &str, &str); 3] = [
    ("blocked", "list", CC351_BLOCKED_LIST),
    ("blocked", "marked", CC351_BLOCKED_MARKED),
    ("blocked", "unmarked", CC351_BLOCKED_UNMARKED),
];

const RECORDED_352: [(&str, &str, &str); 4] = [
    ("blocked", "list", CC352_BLOCKED_LIST),
    ("blocked", "marked", CC352_BLOCKED_MARKED),
    ("blocked", "unmarked", CC352_BLOCKED_UNMARKED),
    ("blocked", "list", CC352_BLOCKED_LIST_JOINED),
];

#[test]
fn the_recorded_fixtures_read_as_their_scripts_expect() {
    let dir = crate::testing::unique("cs-compat-recorded");
    for (script, state, text) in
        RECORDED_336.into_iter().chain(RECORDED_341).chain(RECORDED_346).chain(RECORDED_351).chain(RECORDED_352)
    {
        let folder = dir.join(script);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{state}.ansi")), text).unwrap();
        let expect = format!("{}/../../tools/screen-recorder/expect/{script}.expect", env!("CARGO_MANIFEST_DIR"));
        let sections = sections(&std::fs::read_to_string(expect).expect("the expectations"));
        let wanted = &sections.iter().find(|(name, _)| name == state).expect("the state's section").1;
        assert_eq!(check(&folder, state, wanted), Ok(vec![]), "{script}/{state}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pattern_matches_whole_texts_with_stars_for_any_text() {
    assert!(matches(
        "Yes, and always allow access to * from this project",
        "Yes, and always allow access to x\\y from this project"
    ));
    assert!(matches("a  b", "a b") && matches("*", "") && matches("*b*", "abc") && matches("a*", "a"));
    assert!(!matches("a", "ab") && !matches("a*c", "ab") && !matches("*b", "abc") && !matches("", "a"));
    assert!(matches("ab*ab", "abab") && !matches("ab*ab", "ab"));
    // Either of two values; a single bar is part of a value.
    assert!(matches("- || A (1 previews, running)", "-") && matches("- || A*", "A (1 previews, running)"));
    assert!(!matches("- || A", "B") && !matches("a | b", "a"));
    // Symlink warning expectations allow a wrap on either side of "a".
    let expect = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/screen-recorder/expect/symlink-write.expect");
    let sections = sections(&std::fs::read_to_string(expect).expect("symlink-write.expect"));
    let write = &sections.iter().find(|(name, _)| name == "write").unwrap().1;
    let regrown = &sections.iter().find(|(name, _)| name == "regrown").unwrap().1;
    let req = &write.iter().find(|(k, _)| k == "request").unwrap().1;
    let warn = &write.iter().find(|(k, _)| k == "warning").unwrap().1;
    let regrown_warn = &regrown.iter().find(|(k, _)| k == "warning").unwrap().1;
    for tail in ["via a symlink", "via a | symlink", "via | a symlink", "via | a | symlink"] {
        let w = format!("This will modify /x/note.md (outside working directory) {tail}");
        let r = format!("Create file | linked/note.md | {w} | 1 1");
        assert!(matches(req, &r), "request: {tail}");
        assert!(matches(warn, &w), "warning: {tail}");
        assert!(matches(regrown_warn, &w), "regrown warning: {tail}");
    }
}

#[test]
fn the_fixtures_read_as_the_states_the_check_names() {
    for (fixture, wanted) in [
        (PROMPT_IDLE, "kind = idle\ninput =\nsend = yes\nworking = no\ndialog = none"),
        (PLAIN_TYPED, "kind = input\ninput = Reply with just the word: pong\nsend = no"),
        (WORKING_TOOL, "kind = working\nsend = no"),
        (PLAIN_PASTED_LINES, "kind = input\ninput = -\nlines = line one\\nline two\\nline three\ndialog = none"),
        (ASK_SINGLE, "kind = question\ntitle = Which colour do you prefer?\nhighlight = Red (warm)\ncount = 5"),
        (ASK_OTHER_TYPED, "kind = question\nanswer = my own answer"),
        (FORM_MULTI, "kind = question\nchoices = [ ] Apple | [ ] Pear | [ ] Plum | [ ] Type something | Next | *"),
        (ASK_REVIEW, "kind = review\nanswers = Which size? = Small | Which speed? = Slow\nhighlight = Submit answers"),
        (
            PERM_BASH,
            "kind = permission\ntitle = Do you want to proceed?\ncount = 4\ntell = -\nattention = yes\ndialog = *permission*",
        ),
        (
            PERM_READ_OUTSIDE,
            "kind = permission\ncount = 3\nhighlight = Yes\nattention = yes\nbody = Read file | Read(*h.md)",
        ),
        (PERM_AGENT_BASH, "kind = permission\nrequest = Bash command * from the general-purpose agent | *"),
        (PERM_TWO_AFTER, "kind = permission\nattention = yes\nbody = Bash command*| mkdir par_b"),
        (BLOCKED_ONE, "kind = blocked\nmarks = none\npending = -\nesc-does = close\nbody = mkdir probe_blocked_two"),
        (BLOCKED_ONE_APPROVED, "kind = blocked\nmarks = approve\npending = Esc will approve 1 blocked call"),
        (PLAN, "kind = plan\nkeep = Tell Claude what to change\nsend = no"),
        (MENU_MODEL, "kind = menu\ncount = 5\nesc = yes"),
        (MENU_CONFIG, "kind = panel\nrows = *Search settings*"),
        (REWIND_OPEN, "kind = rewind\nhighlight = (current)"),
        (AGENTS_IDLE, "agents = input\nviewing = -"),
        (AGENTS_OPEN, "agents = select · main"),
        (AGENTS_SECOND, "agents = stop · general-purpose Second pinger"),
        (AGENTS_STOPPED, "agents = clear · general-purpose Second pinger"),
        (AGENT_MESSAGE_IDLE, "kind = idle\nagents = input\nviewing = -"),
        (AGENT_MESSAGE_LIST, "agents = select · main"),
        (AGENT_MESSAGE_HIGHLIGHTED, "agents = stop · general-purpose Count slowly"),
        (AGENT_MESSAGE_VIEWING, "viewing = general-purpose\nagents = select · general-purpose Count slowly"),
        (AGENT_MESSAGE_TYPED, "input = Reply with the word kilo when you are done."),
        (AGENT_MESSAGE_SENT, "viewing = general-purpose\nagents = input"),
        (AGENT_MESSAGE_BACK_LIST, "agents = select · main"),
        (AGENT_MESSAGE_BACK, "viewing = -\nagents = select · main"),
        (AGENT_MESSAGE_ENDED, "shows = Agent \"Count slowly\" finished"),
        (
            super::recorded::REWIND_ACTIONS,
            "kind = rewind-actions
title = Reply with just the word bravo.",
        ),
        (
            super::recorded::REWIND_UP1,
            "kind = rewind
highlight = Reply with just the word charlie.",
        ),
    ] {
        let wanted = sections(&format!("[state]\n{wanted}")).remove(0).1;
        let screen = recorded(fixture);
        for (key, want) in wanted {
            let got = fact(&screen, &key, &want);
            assert!(matches(&want, &got), "{key}: expected {want:?}, got {got:?}");
        }
    }
    let idle = recorded(PROMPT_IDLE);
    let row = (0..idle.rows()).map(|r| idle.row_text(r)).find(|t| t.trim().len() > 3).unwrap();
    let some = row.trim().to_owned();
    assert_eq!(fact(&idle, "shows", &some), some);
    assert_eq!(fact(&idle, "hides", "no such words here"), "no such words here");
    assert_eq!(fact(&idle, "hides", &some), format!("shown: {some}"));
    assert_eq!(fact(&idle, "shows", "no such words here"), "not shown: no such words here");
    // The terminal card starts at the call, its bullet lit or not.
    assert_eq!(
        fact(&recorded(WORKING_TOOL), "card", ""),
        "call: Bash(python -c \"import time; time.sleep(25); print('done25')\")"
    );
    let first = |bytes: &str| {
        let mut t = crate::term::Term::empty((40, 6));
        t.feed(bytes.as_bytes());
        card_first(&t.screen)
    };
    assert_eq!(first("one\r\n  two"), "top: one");
    assert_eq!(first("one\r\n\u{23fa} message\r\n  two"), "bullet: message");
    assert_eq!(first("one\r\n x \u{25cf} not at column 0"), "top: one");
    // The bullet off: the call's shape, with its ⎿ row or the working line under it.
    assert_eq!(first("one\r\n  Bash(ls)\r\n  \u{23bf}  a.txt"), "call: Bash(ls)");
    assert_eq!(first("one\r\n  Read(a.rs)\r\n\r\n\u{2722} Working\u{2026} (3s)"), "call: Read(a.rs)");
    assert_eq!(first("one\r\n  Bash(ls)\r\n  more text"), "top: one", "nothing of a call under it");
    assert_eq!(first("one\r\n  see f(x)\r\n  \u{23bf}  a"), "top: one", "not a call's name");
    assert_eq!(first(""), NONE);
    let either = format!("no such words here | {some}");
    assert_eq!(fact(&idle, "shows-any", &either), either);
    assert_eq!(fact(&idle, "shows-any", "no such words | here"), "none shown: no such words | here");
    // A text that is not there is a mismatch that says what the row holds.
    assert_eq!(fact(&recorded(ASK_OTHER_TYPED), "answer", "something else"), "not shown (my own answer)");
}

#[test]
fn transcripts_branches_and_help_read_as_the_check_names_them() {
    use serde_json::json;
    let dir = crate::testing::Scratch::created("cs-compat-files");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEUlEQVR42mO4WR6OFTEMLQkAcq9pwfhQlf4AAAAASUVORK5CYII=";
    let lines = [
        json!({"type":"user","uuid":"u1","message":{"role":"user","content":"ping it"}}),
        json!({"type":"assistant","thinkingDisplay":"updates","message":{"role":"assistant","stop_reason":"tool_use",
            "content":[{"type":"thinking","thinking":"","signature":"s"}]}}),
        json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},
            "prompt":[{"type":"text","text":"[Image #1] Also say delta."},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":png}}]}}),
        json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn",
            "content":[{"type":"text","text":"delta"}]}}),
    ];
    let transcript = dir.join("transcript.jsonl");
    std::fs::write(&transcript, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    let read = |key| transcript_fact(&transcript, key);
    assert_eq!(read("prompts"), "ping it | [Image #1] Also say delta. (during a turn) [1 pictures]");
    assert_eq!(read("pictures"), "yes");
    assert_eq!(read("turn"), "ping it");
    assert_eq!(read("answers"), "delta");
    assert_eq!(read("thinking"), "updates");
    assert_eq!(read("phase"), "end-turn");
    // A local command typed after the turn ended, with its output: it ends with it.
    let command = [
        json!({"type":"user","message":{"content":"<command-name>/cost</command-name>\n<command-message>cost</command-message>\n<command-args></command-args>"}}),
        json!({"type":"user","message":{"content":"<local-command-stdout>Total cost: $0.00</local-command-stdout>"}}),
    ];
    let after = dir.join("after.jsonl");
    let text: String = lines.iter().chain(&command).map(|l| format!("{l}\n")).collect();
    std::fs::write(&after, text).unwrap();
    assert_eq!(transcript_fact(&after, "phase"), "end-turn");
    let without_output = dir.join("without.jsonl");
    let text: String = lines.iter().chain(&command[..1]).map(|l| format!("{l}\n")).collect();
    std::fs::write(&without_output, text).unwrap();
    assert_eq!(transcript_fact(&without_output, "phase"), "active");
    assert_eq!(read("outputs"), NONE);
    // Command output: kept with its colour codes, or plain (bold alone is no colour).
    let local = |text: &str| json!({"type":"user","message":{"role":"user","content":text}});
    let lines = [
        local("<command-name>/context</command-name>\n<command-args></command-args>"),
        local(
            "<local-command-stdout>\u{1b}[1mContext Usage\u{1b}[22m\n\u{1b}[38;2;153;153;153m⛁ ⛀\u{1b}[39m 12k</local-command-stdout>",
        ),
        local("<command-name>/cost</command-name>"),
        local("<local-command-stdout>\u{1b}[1mTotal cost\u{1b}[22m: $0.01</local-command-stdout>"),
        local("<command-name>/mcp</command-name>"),
        local("<local-command-stdout>No MCP servers configured</local-command-stdout>"),
    ];
    let commands = dir.join("commands.jsonl");
    std::fs::write(&commands, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    assert_eq!(transcript_fact(&commands, "outputs"), "/context: colours | /cost: plain | /mcp: plain");
    // A copy with its agents beside it (`agentcopy`): each agent's end and its own prompts.
    let agents = dir.join("agents").join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    let task = json!({"type":"user","isSidechain":true,"message":{"role":"user","content":"Count slowly"}});
    let message = json!({"type":"user","isSidechain":true,"message":{"role":"user","content":"Reply with kilo"}});
    std::fs::write(agents.join("agent-a1.jsonl"), format!("{task}\n{message}\n")).unwrap();
    std::fs::write(agents.join("agent-a1.meta.json"), r#"{"agentType":"general-purpose","description":"Count"}"#)
        .unwrap();
    let notified = json!({"type":"user","message":{"role":"user","content":
        "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>"}});
    let first = json!({"type":"user","uuid":"u1","message":{"role":"user","content":"ping it"}});
    std::fs::write(dir.join("agents.jsonl"), format!("{first}\n{notified}\n")).unwrap();
    let copy = dir.join("agents.jsonl");
    assert_eq!(transcript_fact(&copy, "agents"), "general-purpose: Count: Finished from Notification");
    assert_eq!(transcript_fact(&copy, "agent-prompts"), "Count slowly | Reply with kilo");
    let branch = dir.join("branched.json");
    std::fs::write(dir.join("branched.id"), "0a1b2c3d-1111-4222-8333-444455556666\n").unwrap();
    let answer = json!({"is_error":false,"session_id":"0a1b2c3d-1111-4222-8333-444455556666","result":"Alpha"});
    std::fs::write(&branch, answer.to_string()).unwrap();
    assert_eq!((branch_fact(&branch, "resumed"), branch_fact(&branch, "words")), ("yes".into(), "alpha".into()));
    let help = dir.join("cli.help.txt");
    std::fs::write(&help, "  -r, --resume [value]\n  --fork-session\n").unwrap();
    assert_eq!(help_fact(&help, "flags", "--resume --fork-session"), "--resume --fork-session");
    assert_eq!(help_fact(&help, "flags", "--resume --gone"), "missing --gone");
    // The check finds a state's file by its name, a snapshot first.
    let wanted = vec![("pictures".to_owned(), "yes".to_owned())];
    assert_eq!(check(&dir, "transcript", &wanted), Ok(Vec::new()));
    assert!(check(&dir, "nothing", &wanted).is_err());
}

#[test]
fn activity_compares_the_rows_down_to_the_input_box_with_another_snapshot() {
    let dir = crate::testing::Scratch::created("cs-compat-activity");
    let rule = "─".repeat(20);
    let snap = |name: &str, above: &str, timer: &str| {
        let text = format!(
            "cursor 2 2\n{above}\n{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on · 2 background tasks\n  ◯ general-purpose  {timer}"
        );
        std::fs::write(dir.join(format!("{name}.ansi")), text).unwrap();
    };
    snap("agents", "Done.", "1m 02s");
    snap("agents_later", "Done.", "1m 05s");
    snap("changed", "Done!", "1m 05s");
    let wanted = |other: &str| vec![("activity".to_owned(), other.to_owned())];
    assert_eq!(check(&dir, "agents_later", &wanted("agents")), Ok(Vec::new()));
    let diffs = check(&dir, "changed", &wanted("agents")).unwrap();
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert!(diffs[0].2.starts_with("other rows than agents"), "{diffs:?}");
    assert_eq!(check(&dir, "agents", &wanted("gone")).unwrap()[0].2, "no snapshot gone");
}
