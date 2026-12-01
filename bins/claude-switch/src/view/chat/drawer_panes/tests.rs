//! A split Claude tab in Chat, gated like a real one and fed the screens recorded from Claude Code
//! 2.1.332: the drawer shows a shell only while Claude Code asks for nothing, comes back to
//! Claude's terminal for whatever is about Claude Code, and Chat never writes to a shell.
use super::*;
use std::time::Duration;

use crate::panes::Axis;
use crate::term::Term;
use crate::view::chat::question::screens::recorded::{
    ASK_SINGLE, MENU_MODEL, PERM_BASH, PERM_WRITE, PLAIN_IDLE, WORKING_TOOL, recorded,
};
use crate::view::chat::submission::ready_tests::Live;
use crate::view::chat::{Gate, QUIET};

const SECOND: Duration = Duration::from_secs(1);

/// The tab split with a shell beside Claude's pane, started in `folder`, showing `text`.
fn split(f: &mut Live, folder: &str, size: (u16, u16), text: &str) -> PaneId {
    let mut shell = Term::empty(size);
    shell.feed(text.as_bytes());
    let tab = f.tab();
    let id = tab.panes.split(Axis::Right, shell).expect("room for a pane");
    tab.panes.folders.push((id, std::path::PathBuf::from(folder)));
    id
}

/// An idle Claude Code in a split tab, the drawer open on Claude's terminal.
fn idle_split() -> (Live, PaneId) {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    let shell = split(&mut f, "C:/work/tiles", (80, 24), "PS C:\\work\\tiles> ");
    f.chat().open_drawer();
    (f, shell)
}

fn shown(f: &mut Live) -> PaneId {
    f.tab().focused_pane()
}

fn shell_text(f: &mut Live, id: PaneId) -> String {
    let t = f.tab().panes.get(id).unwrap();
    (0..t.screen.rows()).map(|r| t.screen.row_text(r)).collect::<Vec<_>>().join("\n")
}

fn message(text: &str) -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{text}\x1b[201~").into_bytes(), b"\r".to_vec()]
}

#[test]
fn the_switcher_shows_a_shell_and_its_keys_and_find_go_there_never_to_claude() {
    let (mut f, shell) = idle_split();
    assert_eq!(shown(&mut f), MAIN, "the drawer opens on Claude's terminal");
    f.app.pick_drawer_pane(shell);
    assert_eq!(shown(&mut f), shell);
    assert!(f.chat().drawer_focus && !f.app.chat_takes_input(), "the keyboard is the shell's");
    // Typed keys go to the shell (the demo echoes them into its screen), not to Claude's.
    f.app.usage.demo_echo = true;
    let claude_before = f.tab().term.screen.row_text(0);
    let input_before = f.chat().last_input;
    f.app.note_chat_terminal_input();
    f.app.term_text("cargo bench");
    assert!(shell_text(&mut f, shell).contains("cargo bench"));
    assert_eq!(f.tab().term.screen.row_text(0), claude_before);
    assert_eq!(f.chat().last_input, input_before, "no input to Claude's terminal");
    assert!(f.chat().shell_typed_at.is_some());
    // Find opens on the shell shown.
    f.app.open_find();
    assert!(f.tab().panes.get(shell).unwrap().find.is_some() && f.tab().term.find.is_none());
    // Claude again from the switcher: the keyboard goes with it.
    f.app.pick_drawer_pane(MAIN);
    assert_eq!(shown(&mut f), MAIN);
    assert!(f.chat().drawer_focus);
    assert!(f.writes().is_empty(), "Chat wrote nothing");
}

#[test]
fn a_question_a_permission_or_a_menu_brings_claudes_terminal_back_without_the_keyboard() {
    for (name, screen) in [("question", ASK_SINGLE), ("bash", PERM_BASH), ("write", PERM_WRITE), ("menu", MENU_MODEL)] {
        let (mut f, shell) = idle_split();
        f.app.pick_drawer_pane(shell);
        assert_eq!(shown(&mut f), shell, "{name}");
        // Claude Code asks while the shell has the keyboard.
        f.show(screen);
        let (_, reason) = f.pass(QUIET);
        assert!(reason.is_some_and(|r| r != Reason::Ended), "{name}: {reason:?}");
        assert_eq!(shown(&mut f), MAIN, "{name}: Claude's terminal again");
        assert_eq!(f.chat().drawer_pick(), MAIN, "{name}: and it stays there");
        // The next key meant for the shell must not land on Claude Code's prompt.
        assert!(!f.chat().drawer_focus, "{name}: the keyboard left the drawer");
        // The switcher offers no shell while Claude Code asks.
        f.app.pick_drawer_pane(shell);
        assert_eq!(shown(&mut f), MAIN, "{name}: no shell while it asks");
        assert!(f.writes().is_empty(), "{name}");
        // Once it is answered the user may look at the shell again.
        f.show(PLAIN_IDLE);
        assert_eq!(f.pass(SECOND).1, None, "{name}");
        f.app.pick_drawer_pane(shell);
        assert_eq!(shown(&mut f), shell, "{name}");
    }
}

#[test]
fn a_question_does_not_hand_the_keyboard_to_claude_while_the_user_types_in_the_shell() {
    let (mut f, shell) = idle_split();
    f.chat().toggle_drawer();
    assert_eq!(f.chat().drawer, Drawer::Closed);
    // The drawer opens by itself for a permission Chat cannot answer, normally with the keyboard;
    // not when a key went to a shell a moment ago.
    f.chat().drawer_pick = shell;
    let now = f.now;
    f.chat().note_shell_input(now);
    f.chat().react_at(Some(Reason::Permission), now);
    assert_eq!(f.chat().drawer, Drawer::Auto(Reason::Permission));
    assert_eq!(shown(&mut f), MAIN);
    assert!(!f.chat().drawer_focus);
    // A card's answer that could not go hands the question to the terminal: Claude's.
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    f.chat().question_failed("The question changed.");
    assert_eq!(shown(&mut f), MAIN);
}

#[test]
fn stop_and_press_enter_bring_claudes_terminal_back_and_stop_goes_to_claude() {
    let (mut f, shell) = idle_split();
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    f.app.pick_drawer_pane(shell);
    assert_eq!(shown(&mut f), shell, "a running turn asks for nothing");
    let before = shell_text(&mut f, shell);
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    assert_eq!(shown(&mut f), MAIN);
    assert!(!f.chat().drawer_focus);
    assert_eq!(f.writes(), [b"\x1b".to_vec()], "Esc went to Claude's terminal");
    assert_eq!(shell_text(&mut f, shell), before, "and nothing to the shell");

    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    let now = f.now;
    AppState::retry_enter(f.tab(), now);
    assert_eq!(shown(&mut f), MAIN);
}

#[test]
fn chat_reads_and_writes_only_claudes_terminal_whatever_the_drawer_shows() {
    let (mut f, shell) = idle_split();
    // The shell shows a screen Claude Code would ask with: Chat does not read it.
    f.tab().panes.get_mut(shell).unwrap().screen = recorded(PERM_BASH);
    f.app.pick_drawer_pane(shell);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None), "Claude's own screen is idle");
    assert_eq!(shown(&mut f), shell);
    // A message goes to Claude's terminal (a click on Send takes the keyboard to the message
    // box); the drawer still shows the shell, whose screen is untouched.
    f.chat().drawer_focus = false;
    let before = shell_text(&mut f, shell);
    f.send("hello");
    assert_eq!(f.writes(), message("hello"));
    assert_eq!(shown(&mut f), shell);
    assert_eq!(shell_text(&mut f, shell), before);
    // And Claude's terminal asking is read while the drawer shows the shell.
    f.show(PERM_BASH);
    assert!(f.pass(QUIET).1.is_some());
    assert_eq!(shown(&mut f), MAIN);
}

#[test]
fn a_closed_shell_leaves_the_drawer_on_claude_without_the_keyboard() {
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    let id = f.tab().id;
    f.app.close_pane_now(id, shell);
    assert_eq!(shown(&mut f), MAIN);
    assert!(!f.chat().drawer_focus);
    assert!(labels(f.tab()).is_empty(), "no switcher once the tab is whole");
}

#[test]
fn the_drawer_opens_on_claude_and_the_terminal_layout_keeps_its_own_focus() {
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    f.chat().toggle_drawer();
    assert_eq!(shown(&mut f), MAIN, "closed");
    f.chat().toggle_drawer();
    assert_eq!(shown(&mut f), MAIN, "opened again: on Claude's terminal");
    f.app.pick_drawer_pane(shell);
    assert!(f.app.set_shown_tab_chat(false));
    assert_eq!(shown(&mut f), shell, "the terminal layout's own focus, the new shell");
    assert!(f.app.set_shown_tab_chat(true));
    assert_eq!(shown(&mut f), MAIN);
}

#[test]
fn shells_are_named_after_their_folders_and_numbered_where_names_repeat() {
    let mut f = Live::new();
    assert!(labels(f.tab()).is_empty());
    let a = split(&mut f, "C:/work/tiles", (40, 10), "");
    let b = split(&mut f, "C:/work/server", (40, 10), "");
    let names = |f: &mut Live| labels(f.tab()).into_iter().map(|(_, l)| l).collect::<Vec<_>>();
    assert_eq!(names(&mut f), ["Claude", "tiles", "server"]);
    let c = split(&mut f, "D:/other/tiles", (40, 10), "");
    assert_eq!(names(&mut f), ["Claude", "Shell 1", "server", "Shell 3"]);
    assert_eq!(labels(f.tab()).iter().map(|(id, _)| *id).collect::<Vec<_>>(), [MAIN, a, b, c]);
    let long = "a-folder-name-much-longer-than-the-switcher-wants";
    f.tab().panes.folders.retain(|(id, _)| *id != b);
    f.tab().panes.folders.push((b, std::path::PathBuf::from(format!("C:/{long}"))));
    assert_eq!(names(&mut f)[2], "a-folder-name-muc…");
}

#[test]
fn a_shell_is_never_resized_to_the_drawer_and_keeps_every_column() {
    use mdshared_ui::gfx::Rect;
    let (mut f, shell) = idle_split();
    // A shell wider and taller than the drawer, with a line as wide as itself.
    let line: String = (0..140).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    {
        let t = f.tab().panes.get_mut(shell).unwrap();
        *t = Term::empty((140, 40));
        t.feed(format!("{line}\r\nPS> ").as_bytes());
    }
    f.app.pick_drawer_pane(shell);
    let drawer = Rect::new(0.0, 500.0, 600.0, 200.0);
    let window = Rect::new(0.0, 0.0, 600.0, 700.0);
    f.app.layout_terminals(drawer, window, 1.0);
    let m = f.app.metrics.unwrap();
    let t = f.tab().panes.get(shell).unwrap();
    assert_eq!((t.screen.cols(), t.screen.rows()), (140, 40), "its own size");
    assert_eq!(t.screen.row_text(0).trim_end(), line, "no column lost");
    // The grid sits behind the drawer's window, the cursor (row 1, column 4) in sight.
    let view = crate::termapp::inner(drawer);
    let grid = f.app.term_area;
    assert_eq!((grid.x, grid.y), (view.x, view.y), "the cursor shows at the top left");
    assert_eq!(m.grid_size(grid), (140, 40));
    assert_eq!(m.cell_at(grid, view.x + 1.0, view.y + 1.0), Some((0, 0)), "the mouse maps to its cells");
    // Shift+wheel moves it sideways, up to its last column; typing follows the cursor again.
    let (x, y) = (view.cx(), view.cy());
    assert!(f.app.drawer_wheel_sideways(x, y, -40_000.0));
    f.app.layout_terminals(drawer, window, 1.0);
    let most = 140 - m.grid_size(view).0;
    assert_eq!(first_column(&m, view, f.app.term_area), most);
    assert!(f.app.drawer_wheel_sideways(x, y, 120.0));
    f.app.layout_terminals(drawer, window, 1.0);
    let back = first_column(&m, view, f.app.term_area);
    assert!(back > 0 && back < most, "{back}");
    f.app.note_chat_terminal_input();
    f.app.layout_terminals(drawer, window, 1.0);
    assert_eq!(first_column(&m, view, f.app.term_area), 0);
    assert!(!f.app.drawer_wheel_sideways(x, y - 400.0, -40.0), "not over the drawer");
    // Below the drawer's last row, the window follows the cursor down.
    {
        let t = f.tab().panes.get_mut(shell).unwrap();
        t.feed("\r\n".repeat(30).as_bytes());
    }
    f.app.layout_terminals(drawer, window, 1.0);
    let cursor = f.tab().panes.get(shell).unwrap().screen.cursor().row;
    let rows = m.grid_size(view).1;
    let top = ((view.y - f.app.term_area.y) / m.cell_h()).round() as usize;
    assert_eq!(top, cursor + 1 - rows);
    // Back in the terminal layout the shell is fitted to its pane, its line whole.
    assert!(f.app.set_shown_tab_chat(false));
    assert_eq!(f.tab().panes.get(shell).unwrap().screen.row_text(0).trim_end(), line);
}

#[test]
fn keys_typed_for_the_shell_go_nowhere_once_claude_code_takes_the_drawer_back_until_a_click() {
    // Review F6: the shell has the keyboard and Claude Code rings its bell (no card answers it).
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    assert!(f.chat().drawer_focus && !f.app.chat_takes_input());
    let now = f.now;
    f.chat().note_shell_input(now);
    f.chat().react_at(Some(Reason::Bell), now);
    assert_eq!(shown(&mut f), MAIN);
    assert!(!f.chat().drawer_focus, "not Claude Code's prompt");
    assert!(f.app.chat_takes_input(), "the keys come to Chat");
    // ... where none is taken: no text, no paste, no Enter reaches the message box or the gate.
    assert!(f.chat().shell_keys_notice().is_none(), "nothing said before a key went nowhere");
    assert!(f.app.chat_paste(), "the paste is swallowed");
    assert!(f.chat().editor.text.is_empty());
    assert_eq!(f.chat().shell_keys_notice(), Some(SHELL_KEYS_HELD));
    assert!(f.chat().hold_shell_key(), "every later key too");
    // Long after the last key, the terminal still does not take the keyboard by itself.
    assert!(f.chat().keeps_keyboard(now + Duration::from_secs(60)));
    f.chat().question_failed("The question changed.");
    assert!(!f.chat().drawer_focus);
    assert!(f.writes().is_empty());
    // A click lets Chat take keys again.
    f.chat().release_shell_keys();
    assert!(!f.chat().hold_shell_key() && f.chat().shell_keys_notice().is_none());

    // With the keyboard outside the drawer (the message box clicked), nothing is held.
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    f.chat().drawer_focus = false;
    let now = f.now;
    f.chat().react_at(Some(Reason::Bell), now);
    assert!(!f.chat().hold_shell_key());
    // Nor when the user picks Claude's pane in the switcher: the keyboard goes there with it.
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    f.app.pick_drawer_pane(MAIN);
    assert!(!f.chat().hold_shell_key() && f.chat().drawer_focus);
}

#[test]
fn a_drag_or_reported_press_in_the_shell_ends_when_claude_code_takes_the_drawer_back() {
    // Review F43: the release goes to Claude's terminal, so the shell would stay pressed.
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    let t = f.tab().panes.get_mut(shell).unwrap();
    t.selecting = true;
    t.reported = Some(mdshared_term::MouseButton::Left);
    f.show(ASK_SINGLE);
    f.pass(QUIET);
    assert_eq!(shown(&mut f), MAIN);
    let t = f.tab().panes.get(shell).unwrap();
    assert!(!t.selecting && t.reported.is_none());
    assert!(f.writes().is_empty(), "nothing to Claude's terminal");
    // A shell the drawer shows keeps its drag.
    let (mut f, shell) = idle_split();
    f.app.pick_drawer_pane(shell);
    f.tab().panes.get_mut(shell).unwrap().selecting = true;
    f.pass(SECOND);
    assert_eq!(shown(&mut f), shell);
    assert!(f.tab().panes.get(shell).unwrap().selecting);
}
