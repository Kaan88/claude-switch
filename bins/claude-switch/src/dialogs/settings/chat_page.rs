//! Settings › Chat: the quick-command chips under the message box (which, in what order, the
//! user's own command lines, what the Compact chip runs) and the switch for answering the CLI's
//! menus from the chat.
//!
//! The order is a row of slots, each a dropdown of the chips: picking a chip that sits in another
//! slot swaps the two, "None" hides the slot's chip. Own commands are text rows saved as typed
//! whenever the text is a command line; the page is not rebuilt for them, so the caret stays.
use super::{AppState, Dialog, Row};
use claude_switch_core::config::{ChatEngine, ChatPrefs, OWN_COMMANDS, QUICK_CHIPS};
use mdshared_ui::settings::Value;

pub(crate) const CHAT: &str = "Chat";
/// Slot `n` of the chip order is `CHIP_SLOT + n`.
pub(super) const CHIP_SLOT: u32 = 200;
/// Own command `n` is `OWN_COMMAND + n`.
pub(super) const OWN_COMMAND: u32 = 220;
pub(super) const RESET_CHIPS: u32 = 230;
pub(super) const SET_ANSWER_MENUS: u32 = 231;
pub(super) const SET_COMPACT_CHIP: u32 = 232;
pub(super) const SET_GOAL_NUDGES: u32 = 233;
pub(super) const SET_ENGINE: u32 = 234;
pub(super) const SET_SUGGESTIONS: u32 = 235;
pub(super) const SET_GOAL_WAIT: u32 = 236;
pub(super) const SET_CONTINUE_LIMIT: u32 = 237;
/// How Chat talks to Claude Code, in the order of the choice: the terminal first (the default
/// while JSON mode is being built; owner: default only once fully built).
const ENGINE_CHOICES: [&str; 2] = ["Through the terminal", "Directly (JSON)"];
const NONE: &str = "None";
/// What the Compact chip runs, in the order of the choice: the plugin first (the default).
const COMPACT_CHOICES: [&str; 2] = ["Switch handover plugin", "Claude Code /compact"];
/// How many reminders in a row a goal sends before it pauses: the choices offered.
const GOAL_NUDGES: [u8; 8] = [1, 2, 3, 5, 8, 10, 15, 20];

/// The offered limits, with a saved one that is not among them (a hand-edited file) in its place.
fn goal_nudges(st: &AppState) -> Vec<u8> {
    let mut limits = GOAL_NUDGES.to_vec();
    let saved = st.config.chat.goal_nudges;
    if let Err(at) = limits.binary_search(&saved) {
        limits.insert(at, saved);
    }
    limits
}

pub(super) fn chips(st: &AppState) -> Vec<Row> {
    let prefs = &st.config.chat;
    let shown: Vec<&str> = prefs.shown().collect();
    let mut options: Vec<&str> = QUICK_CHIPS.iter().map(|(_, label)| *label).collect();
    options.push(NONE);
    let mut rows = vec![Row::header("Quick commands")];
    for slot in 0..QUICK_CHIPS.len() {
        let value =
            shown.get(slot).and_then(|key| QUICK_CHIPS.iter().position(|(k, _)| k == key)).unwrap_or(QUICK_CHIPS.len());
        let row = Row::choice(CHIP_SLOT + slot as u32, format!("Chip {}", slot + 1), &options, value);
        rows.push(match slot {
            0 => row.help("Left to right. Taking a chip from another slot swaps."),
            _ => row,
        });
    }
    for (slot, command) in prefs.commands.iter().enumerate().take(OWN_COMMANDS) {
        rows.push(
            Row::text(OWN_COMMAND + slot as u32, format!("Own command {}", slot + 1), command.as_str())
                .placeholder("/review --strict")
                .help(if slot == 0 {
                    "A chip after the others sends this line."
                } else {
                    "Shown when there is room on the chip row."
                }),
        );
    }
    rows.push(Row::action(RESET_CHIPS, "Chips and own commands", "Restore defaults"));
    rows.push(
        Row::choice(SET_COMPACT_CHIP, "Compact chip runs", &COMPACT_CHOICES, usize::from(!prefs.compact_handover))
            .help("Handover needs the plugin."),
    );
    rows
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let prefs = &st.config.chat;
    let mut opening = super::claude_tab_rows(st);
    let mut rows = vec![Row::header("Claude tabs only · Opening")];
    if cfg!(windows) {
        rows.push(opening.remove(0));
    }
    rows.push(
        Row::choice(
            SET_ENGINE,
            "Chat talks to Claude Code",
            &ENGINE_CHOICES,
            usize::from(prefs.engine() == ChatEngine::Json),
        )
        .help("Direct: MCP questions are declined."),
    );
    rows.push(Row::header("While you chat"));
    rows.push(
        Row::toggle(SET_ANSWER_MENUS, "Answer menus from the chat", prefs.answer_menus)
            .help("Menus and permission prompts as cards. Off: terminal."),
    );
    rows.push(Row::action(super::EDIT_CHIPS, "Quick commands under the message box", "Edit…"));
    rows.push(Row::header("Goals in Claude and native tabs"));
    let limits = goal_nudges(st);
    let labels: Vec<String> = limits.iter().map(u8::to_string).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let value = limits.iter().position(|n| *n == prefs.goal_nudges).unwrap_or(0);
    rows.push(
        Row::choice(SET_GOAL_NUDGES, "Reminders in a row", &labels, value)
            .help("Then the goal pauses. Set a goal from a tab's menu."),
    );
    let wait = if prefs.goal_wait_minutes == 0 { "Off".into() } else { prefs.goal_wait_minutes.to_string() };
    rows.push(
        Row::text(SET_GOAL_WAIT, "Remind a waiting goal after", wait).help("1 to 240 minutes, or Off: never reminded."),
    );
    rows.push(Row::header("Usage limit"));
    rows.push(
        Row::toggle(SET_CONTINUE_LIMIT, "Continue after the usage limit", prefs.continue_after_limit)
            .help("Early: once it resets, if Claude Code does not."),
    );
    rows.push(Row::header("Terminal and idle tabs"));
    rows.extend(opening);
    rows
}

pub(super) fn owns(id: u32) -> bool {
    (CHIP_SLOT..CHIP_SLOT + QUICK_CHIPS.len() as u32).contains(&id)
        || (OWN_COMMAND..OWN_COMMAND + OWN_COMMANDS as u32).contains(&id)
        || matches!(
            id,
            RESET_CHIPS
                | SET_ANSWER_MENUS
                | SET_COMPACT_CHIP
                | SET_GOAL_NUDGES
                | SET_GOAL_WAIT
                | SET_ENGINE
                | SET_SUGGESTIONS
                | SET_CONTINUE_LIMIT
        )
}

/// Applies a change or action of this page and saves it; false when it was not this page's.
pub(super) fn apply(st: &mut AppState, id: u32, value: Option<Value>) -> bool {
    if !owns(id) {
        return false;
    }
    if st.config_damaged {
        return true;
    }
    let prefs = &mut st.config.chat;
    let rebuild = match (id, value) {
        (RESET_CHIPS, None) => {
            // Restore defaults is for the chips and own commands only.
            let kept = ChatPrefs { chips: Vec::new(), commands: Vec::new(), ..prefs.clone() };
            *prefs = ChatPrefs { chips: ChatPrefs::default().chips, commands: ChatPrefs::default().commands, ..kept };
            true
        }
        (SET_GOAL_NUDGES, Some(Value::Choice(i))) => {
            let Some(limit) = goal_nudges(st).get(i).copied() else { return true };
            st.config.chat.goal_nudges = limit;
            st.save_config();
            return true;
        }
        (SET_GOAL_WAIT, Some(Value::Text(value))) => {
            // 0 is Off too. Each keystroke arrives here: the field keeps what is typed (no redraw,
            // which would undo typing such as "O" on the way to "Off"); a value not taken saves
            // nothing, and the page shows the saved value when it is drawn again.
            prefs.goal_wait_minutes = if value.trim().eq_ignore_ascii_case("off") {
                0
            } else if let Ok(n @ 0..=claude_switch_core::goal::MAX_WAIT_MINUTES) = value.trim().parse::<u8>() {
                n
            } else {
                return true;
            };
            false
        }
        (SET_COMPACT_CHIP, Some(Value::Choice(i))) if i < COMPACT_CHOICES.len() => {
            prefs.compact_handover = i == 0;
            false
        }
        // Applies to new tabs and a tab's next start; a running process is never restarted.
        (SET_ENGINE, Some(Value::Choice(i))) if i < ENGINE_CHOICES.len() => {
            prefs.engine = Some(if i == 1 { ChatEngine::Json } else { ChatEngine::Terminal });
            false
        }
        (SET_CONTINUE_LIMIT, Some(Value::Bool(b))) => {
            prefs.continue_after_limit = b;
            false
        }
        (SET_ANSWER_MENUS, Some(Value::Bool(b))) => {
            prefs.answer_menus = b;
            false
        }
        // A process asks for suggestions from its start; turning them off hides them at once in
        // every JSON tab, turning them on applies from a tab's next start. A tab that has not
        // started yet starts as the setting is then (`stream_tab::spawn_now`).
        (SET_SUGGESTIONS, Some(Value::Bool(b))) => {
            prefs.prompt_suggestions = b;
            st.set_native_prompt_suggestions(b);
            if !b {
                for tab in &mut st.tabs.list {
                    if let Some(stream) = tab.stream.as_mut() {
                        stream.suggestions = false;
                        if let Some(pane) = tab.pane.as_mut() {
                            pane.chat.drop_suggestion();
                        }
                    }
                }
            }
            false
        }
        (id, Some(Value::Choice(i))) if id >= CHIP_SLOT && id < CHIP_SLOT + QUICK_CHIPS.len() as u32 => {
            prefs.set_slot((id - CHIP_SLOT) as usize, QUICK_CHIPS.get(i).map(|(key, _)| *key));
            true
        }
        // Not a command line (yet): nothing is saved.
        (id, Some(Value::Text(text))) if id >= OWN_COMMAND && prefs.set_command((id - OWN_COMMAND) as usize, &text) => {
            false
        }
        _ => return true,
    };
    st.save_config();
    if rebuild {
        refresh(st);
    }
    true
}

fn refresh(st: &mut AppState) {
    let rows = chips(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == CHAT
        && settings.form.value(CHIP_SLOT).is_some()
    {
        settings.form.set_rows(rows);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{page_form, settings, settings_outcome};
    use super::*;
    use crate::source::Source;
    use mdshared_ui::settings::Outcome;

    fn change(st: &mut AppState, id: u32, value: Value) {
        settings_outcome(st, Outcome::Changed { id, value });
    }

    fn slots(st: &AppState) -> Vec<usize> {
        let Some(Dialog::Settings(s)) = &st.dialog else { panic!("Settings must be open") };
        (0..QUICK_CHIPS.len())
            .map(|n| match s.form.value(CHIP_SLOT + n as u32) {
                Some(Value::Choice(i)) => i,
                _ => panic!("slot {n} must be a choice"),
            })
            .collect()
    }

    #[test]
    fn continue_after_the_usage_limit_is_off_until_switched_on() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        assert!(!st.config.chat.continue_after_limit);
        change(&mut st, SET_CONTINUE_LIMIT, Value::Bool(true));
        assert!(st.config.chat.continue_after_limit);
        change(&mut st, SET_CONTINUE_LIMIT, Value::Bool(false));
        assert!(!st.config.chat.continue_after_limit);
    }

    #[test]
    fn slots_reorder_hide_and_restore_the_chips() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        settings_outcome(&mut st, Outcome::Action(super::super::EDIT_CHIPS));
        assert_eq!(slots(&st), [0, 1, 2, 3, 4, 5, 6]);
        change(&mut st, CHIP_SLOT, Value::Choice(5));
        assert_eq!(st.config.chat.chips[..2], ["clear", "effort"]);
        assert_eq!(slots(&st), [5, 1, 2, 3, 4, 0, 6], "the page shows the swap");
        change(&mut st, CHIP_SLOT + 1, Value::Choice(QUICK_CHIPS.len()));
        assert!(!st.config.chat.chips.iter().any(|c| c == "effort"));
        assert_eq!(slots(&st)[6], QUICK_CHIPS.len(), "the last slot is empty");
        change(&mut st, CHIP_SLOT + 6, Value::Choice(1));
        assert_eq!(st.config.chat.chips.last().map(String::as_str), Some("effort"));
        change(&mut st, OWN_COMMAND + 2, Value::Text("review --strict".into()));
        assert_eq!(st.config.chat.commands[2], "/review --strict");
        change(&mut st, OWN_COMMAND + 2, Value::Text("/".into()));
        assert_eq!(st.config.chat.commands[2], "/review --strict", "a non-command is not saved");
        change(&mut st, SET_ANSWER_MENUS, Value::Bool(false));
        settings_outcome(&mut st, Outcome::Action(RESET_CHIPS));
        assert_eq!(st.config.chat, ChatPrefs { answer_menus: false, ..ChatPrefs::default() });
        assert_eq!(slots(&st), [0, 1, 2, 3, 4, 5, 6]);
    }

    /// How Chat talks to Claude Code: the terminal unless chosen (JSON mode is off by default),
    /// saved only once chosen, and kept by Restore defaults.
    #[test]
    fn the_engine_is_the_terminal_until_json_is_chosen() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        let choice = |st: &AppState| {
            let Some(Dialog::Settings(s)) = &st.dialog else { panic!("Settings must be open") };
            s.form.value(SET_ENGINE)
        };
        assert_eq!(st.config.chat.engine, None);
        assert_eq!(choice(&st), Some(Value::Choice(0)), "through the terminal by default");
        change(&mut st, SET_ENGINE, Value::Choice(1));
        assert_eq!(st.config.chat.engine, Some(ChatEngine::Json));
        settings_outcome(&mut st, Outcome::Action(RESET_CHIPS));
        assert_eq!(st.config.chat.engine, Some(ChatEngine::Json), "Restore defaults is for the chips");
        change(&mut st, SET_ENGINE, Value::Choice(0));
        assert_eq!(st.config.chat.engine(), ChatEngine::Terminal);
    }

    /// Next-prompt suggestions: off by default, saved when turned on, kept by Restore defaults;
    /// turning them off hides a JSON tab's suggestion at once and stops showing new ones.
    #[test]
    fn suggestions_are_off_by_default_and_turning_them_off_hides_them_at_once() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.start_demo_session();
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        assert!(!st.config.chat.prompt_suggestions);
        change(&mut st, SET_SUGGESTIONS, Value::Bool(true));
        assert!(st.config.chat.prompt_suggestions);
        st.config.chat.trusted_folders = vec!["c:/work".into()];
        settings_outcome(&mut st, Outcome::Action(RESET_CHIPS));
        assert!(st.config.chat.prompt_suggestions, "Restore defaults is for the chips");
        assert_eq!(st.config.chat.trusted_folders, ["c:/work"], "and keeps the trusted folders");
        let link: std::sync::Arc<dyn claude_switch_stream::child::Link + Sync> =
            std::sync::Arc::new(claude_switch_stream::fake::Fake::new());
        let tab = st.tabs.shown_mut().unwrap();
        let mut stream = crate::stream_tab::StreamTab::new(link, None, None);
        stream.suggestions = true;
        tab.stream = Some(stream);
        tab.pane.as_mut().unwrap().chat.suggest_for_test("go on");
        change(&mut st, SET_SUGGESTIONS, Value::Bool(false));
        let tab = st.tabs.shown_mut().unwrap();
        assert!(!tab.stream.as_ref().unwrap().suggestions);
        assert_eq!(tab.pane.as_ref().unwrap().chat.suggestion(), None);
    }

    /// What the Compact chip runs: the plugin by default, saved when changed, and kept by
    /// Restore defaults (which is for the chips and own commands).
    #[test]
    fn the_compact_chip_choice_defaults_to_the_handover_and_is_saved() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        settings_outcome(&mut st, Outcome::Action(super::super::EDIT_CHIPS));
        let choice = |st: &AppState| {
            let Some(Dialog::Settings(s)) = &st.dialog else { panic!("Settings must be open") };
            s.form.value(SET_COMPACT_CHIP)
        };
        assert!(st.config.chat.compact_handover);
        assert_eq!(choice(&st), Some(Value::Choice(0)), "the handover plugin is the default");
        change(&mut st, SET_COMPACT_CHIP, Value::Choice(1));
        assert!(!st.config.chat.compact_handover, "Claude Code /compact");
        change(&mut st, SET_COMPACT_CHIP, Value::Choice(7));
        assert!(!st.config.chat.compact_handover, "a choice the page does not have changes nothing");
        settings_outcome(&mut st, Outcome::Action(RESET_CHIPS));
        assert!(!st.config.chat.compact_handover, "Restore defaults keeps it");
        assert_eq!(choice(&st), Some(Value::Choice(1)));
        change(&mut st, SET_COMPACT_CHIP, Value::Choice(0));
        assert!(st.config.chat.compact_handover);
    }

    /// How many reminders a goal sends in a row: five by default, saved when changed, kept by
    /// Restore defaults, and a hand-edited value keeps its place among the choices.
    #[test]
    fn the_goal_reminder_limit_is_a_choice_that_is_saved() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        let choice = |st: &AppState| {
            let Some(Dialog::Settings(s)) = &st.dialog else { panic!("Settings must be open") };
            s.form.value(SET_GOAL_NUDGES)
        };
        assert_eq!((st.config.chat.goal_nudges, choice(&st)), (5, Some(Value::Choice(3))));
        change(&mut st, SET_GOAL_NUDGES, Value::Choice(5));
        assert_eq!(st.config.chat.goal_nudges, 10);
        change(&mut st, SET_GOAL_NUDGES, Value::Choice(40));
        assert_eq!(st.config.chat.goal_nudges, 10, "a choice the page does not have changes nothing");
        settings_outcome(&mut st, Outcome::Action(RESET_CHIPS));
        assert_eq!(st.config.chat.goal_nudges, 10, "Restore defaults is for the chips");
        st.config.chat.goal_nudges = 7;
        assert_eq!(goal_nudges(&st), [1, 2, 3, 5, 7, 8, 10, 15, 20]);
    }

    #[test]
    fn a_waiting_goals_delay_accepts_off_and_whole_minutes() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.dialog = Some(settings(&mut st, Some(CHAT)));
        // Typed key by key: every prefix goes through, the saved value follows only what is taken.
        for (input, saved) in [
            ("O", 30),
            ("Of", 30),
            ("Off", 0),
            ("", 0),
            ("1", 1),
            ("12", 12),
            ("120", 120),
            ("1200", 120),
            ("0", 0),
            ("3", 3),
            ("30", 30),
        ] {
            change(&mut st, SET_GOAL_WAIT, Value::Text(input.into()));
            assert_eq!(st.config.chat.goal_wait_minutes, saved, "{input:?}");
            let Some(Dialog::Settings(form)) = &st.dialog else { panic!("Settings must be open") };
            assert_eq!(form.form.value(SET_GOAL_WAIT), Some(Value::Text("30".into())), "never redrawn while typed");
        }
    }

    #[test]
    fn the_page_uses_one_control_per_kind_of_setting() {
        let st = AppState::new(Source::Demo, None, Default::default());
        let index = super::super::pages().iter().position(|(name, _)| *name == CHAT).unwrap();
        let form = page_form(&st, index);
        for row in form.rows().iter().chain(chips(&st).iter()) {
            match row {
                Row::Choice { id, options, .. } if *id == SET_COMPACT_CHIP => {
                    assert_eq!(options, &["Switch handover plugin", "Claude Code /compact"]);
                }
                Row::Choice { id, options, .. } if *id == SET_ENGINE => {
                    assert_eq!(options, &["Through the terminal", "Directly (JSON)"]);
                }
                Row::Choice { id, options, .. } if *id == SET_GOAL_NUDGES => {
                    assert_eq!(options, &["1", "2", "3", "5", "8", "10", "15", "20"]);
                }
                Row::Choice { id, .. } if *id == super::super::SET_SLEEP_IDLE => {}
                Row::Choice { id, options, .. } => {
                    assert!(owns(*id) && *id < OWN_COMMAND && options.len() == QUICK_CHIPS.len() + 1)
                }
                Row::Text { id, .. } => assert!(*id == SET_GOAL_WAIT || (OWN_COMMAND..RESET_CHIPS).contains(id)),
                Row::Toggle { id, .. } => {
                    assert!(matches!(
                        *id,
                        SET_ANSWER_MENUS
                            | SET_CONTINUE_LIMIT
                            | super::super::SET_EMBEDDED
                            | super::super::SET_CLASSIC_VIEW
                            | super::super::SET_TRIM_IDLE
                    ))
                }
                Row::Action { id, .. } => assert!(matches!(*id, RESET_CHIPS | super::super::EDIT_CHIPS)),
                Row::Header(_) => {}
                Row::Number { .. } => panic!("no number rows"),
            }
        }
    }
}
