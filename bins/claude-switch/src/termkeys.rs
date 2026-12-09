//! What a key, a paste or a wheel notch does while a terminal tab is shown: one of the window's
//! own few shortcuts, a copy or a paste, a scroll of the scrollback, or bytes for the program
//! (`mdshared_term::input`). Pure functions of the event and the screen's modes, so every
//! decision is tested here without a window or a program.

use mdshared_term::{Key, Modes, MouseMode, Screen, input};
use mdshared_ui::keys::{KeyName, Mods};

use crate::actions;

/// Key conventions of the launched program; not a negotiated terminal mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Keyboard {
    Classic,
    Claude,
}

/// A solid rule as Claude Code draws above and below its input box.
fn input_rule(text: &str) -> bool {
    let text = text.trim();
    text.chars().count() >= 20 && text.chars().all(|c| c == '─')
}

/// Hints Claude Code shows in the row under its input box (its mode line), lower case.
const FOOTER_HINTS: [&str; 3] = ["shift+tab to cycle", "? for shortcuts", "esc to interrupt"];

/// The cursor is in Claude Code's input box. Its classic and its full-screen view draw the box
/// alike, the full-screen view on the alternate screen (Claude Code 2.1.332): a solid rule, a row
/// starting with `❯`, the draft's rows, another solid rule. A draft may hold rule lines of its own
/// (box art, a table border) and the cursor may sit on one, so the box's top is the nearest rule
/// with a `❯` row under it at or above the cursor, and any rule below the cursor may close it.
/// When the draft is taller than the screen its top is gone; the box is then known by Claude
/// Code's mode line under a rule below the cursor. In doubt inside such a box this says yes:
/// Shift+Enter then starts a line, where a plain Return would submit the unfinished draft.
pub fn claude_input_at_cursor(screen: &Screen) -> bool {
    let cursor = screen.cursor().row;
    let text = |row: usize| screen.row_text(row);
    let rule = |row: usize| input_rule(&text(row));
    let footer = |row: usize| {
        let row = text(row).to_lowercase();
        FOOTER_HINTS.iter().any(|hint| row.contains(hint))
    };
    let below = cursor + 1..screen.rows();
    if !below.clone().any(rule) {
        return false;
    }
    // `>` where Claude Code draws without Unicode (no `TERM` on Windows).
    let top = (0..cursor).rev().any(|row| rule(row) && text(row + 1).trim_start().starts_with(['❯', '>']));
    top || below.into_iter().any(|row| rule(row) && row + 1 < screen.rows() && footer(row + 1))
}

/// The conventions a key is encoded with now. A Claude tab keeps Claude Code's (Shift+Enter as
/// CSI-u) on the main screen, where only Claude Code's classic view draws, and on the alternate
/// screen only while it shows Claude Code's input box (its full-screen view). Any other program
/// on the alternate screen, such as an editor Claude Code opened, gets the classic keys: one that
/// does not read CSI-u would type it as stray characters.
pub fn keyboard_now(keyboard: Keyboard, screen: &Screen) -> Keyboard {
    match keyboard {
        Keyboard::Claude if screen.modes().alt_screen && !claude_input_at_cursor(screen) => Keyboard::Classic,
        keyboard => keyboard,
    }
}

/// What a key press in a terminal tab comes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// One of the window's commands ([`actions`]): the shortcuts that stay with the window.
    Command(u32),
    /// Open the find bar (Ctrl+Shift+F, as in Windows Terminal).
    Find,
    /// Copy the selection.
    Copy,
    /// Paste the clipboard.
    Paste,
    /// Scroll the scrollback by this many pages, up being positive.
    Page(i32),
    /// Bytes for the program.
    Send(Vec<u8>),
    /// Nothing (a key the terminal has no bytes for).
    None,
}

/// The shortcuts that stay with the window in every tab. Ctrl+K alone is the program's: the
/// command palette is Ctrl+Shift+K here.
pub fn shortcut(name: &KeyName, mods: Mods) -> Option<u32> {
    let plain_ctrl = mods.ctrl && !mods.alt;
    if !plain_ctrl {
        return None;
    }
    Some(match (name, mods.shift) {
        (KeyName::Tab, false) => actions::NEXT_TAB,
        (KeyName::Tab, true) => actions::PREV_TAB,
        (KeyName::Char('w'), true) => actions::CLOSE_TAB,
        (KeyName::Char('t'), true) => actions::NEW_SHELL,
        (KeyName::Char('k'), true) => actions::PALETTE,
        (KeyName::Char('p'), true) => actions::SWITCHER,
        (KeyName::Char('e'), true) => actions::SESSION_VIEW,
        _ => return None,
    })
}

/// Ctrl+Shift+F (Command+F on a Mac): the find bar of what has the keyboard, as in a terminal tab.
pub fn is_find(name: &KeyName, mods: Mods) -> bool {
    key(Some(name), mods, None, &Modes::default(), false, Keyboard::Classic) == KeyAction::Find
}

/// The terminal's key for the toolkit's.
pub fn term_key(name: &KeyName) -> Key {
    match *name {
        KeyName::Char(c) => Key::Char(c),
        KeyName::F(n) => Key::F(n),
        KeyName::Tab => Key::Tab,
        KeyName::Escape => Key::Escape,
        KeyName::Enter => Key::Enter,
        KeyName::Space => Key::Space,
        KeyName::Backspace => Key::Backspace,
        KeyName::Delete => Key::Delete,
        KeyName::Home => Key::Home,
        KeyName::End => Key::End,
        KeyName::PageUp => Key::PageUp,
        KeyName::PageDown => Key::PageDown,
        KeyName::Up => Key::Up,
        KeyName::Down => Key::Down,
        KeyName::Left => Key::Left,
        KeyName::Right => Key::Right,
    }
}

/// The terminal's modifiers for the toolkit's. On macOS Command ([`Mods::ctrl`] there) is the
/// window's and never reaches the program: the program's Ctrl is the Control key.
pub fn term_mods(mods: Mods) -> mdshared_term::Mods {
    let ctrl = if MAC { mods.control } else { mods.ctrl || mods.control };
    mdshared_term::Mods { ctrl, shift: mods.shift, alt: mods.alt }
}

/// Whether this is a Mac, where Command is the window's modifier and Option types characters.
const MAC: bool = mdshared_ui::keys::MAC;

/// macOS: what Command with a key does in a terminal tab. Command is the window's alone, as in
/// Terminal.app: Command+C copies (nothing without a selection; Command+Shift+C copies as Ctrl+Shift+C does elsewhere), Command+V pastes, Command+F finds,
/// and any other Command key is not sent to the program.
fn mac_command(name: &KeyName, mods: Mods, selected: bool) -> KeyAction {
    match name {
        KeyName::Char('c') if !mods.alt && (selected || mods.shift) => KeyAction::Copy,
        KeyName::Char('v') if !mods.alt => KeyAction::Paste,
        KeyName::Char('f') if !mods.alt => KeyAction::Find,
        _ => KeyAction::None,
    }
}

/// Text that types something: not empty and no control characters in it.
fn printable(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
}

/// What a key press does in a terminal tab. `name` and `text` are the host's
/// ([`mdshared_ui::host::KeyPress`]); `selected` says whether there is a selection to copy.
pub fn key(
    name: Option<&KeyName>,
    mods: Mods,
    text: Option<&str>,
    modes: &Modes,
    selected: bool,
    keyboard: Keyboard,
) -> KeyAction {
    let Some(name) = name else {
        // A key the toolkit has no name for: whatever text it typed.
        return printable(text).map_or(KeyAction::None, |t| KeyAction::Send(t.as_bytes().to_vec()));
    };
    if let Some(id) = shortcut(name, mods) {
        return KeyAction::Command(id);
    }
    if MAC && mods.ctrl {
        return mac_command(name, mods, selected);
    }
    let ctrl_shift = mods.ctrl && mods.shift && !mods.alt;
    match name {
        KeyName::Char('c') if ctrl_shift => return KeyAction::Copy,
        KeyName::Char('f') if ctrl_shift => return KeyAction::Find,
        KeyName::Char('v') if mods.ctrl && !mods.alt => return KeyAction::Paste,
        KeyName::Char('c') if mods.ctrl && !mods.shift && !mods.alt && selected => return KeyAction::Copy,
        KeyName::PageUp if mods.shift && !mods.ctrl && !mods.alt && !modes.alt_screen => return KeyAction::Page(1),
        KeyName::PageDown if mods.shift && !mods.ctrl && !mods.alt && !modes.alt_screen => {
            return KeyAction::Page(-1);
        }
        _ => {}
    }
    let tm = term_mods(mods);
    match name {
        // The classic encoder drops Shift on Return. Use the distinct CSI-u key rather
        // than sending a carriage return that would submit Claude Code's prompt.
        KeyName::Enter if keyboard == Keyboard::Claude && tm.shift && !tm.ctrl && !tm.alt => {
            KeyAction::Send(b"\x1b[13;2u".to_vec())
        }
        // xkb names the key Space whatever it typed: a dead key then Space types the accent alone
        // (`~`, `^`, `` ` `` on many layouts), and a Space inside a Compose sequence types nothing
        // yet. Windows keeps its encoder's space.
        KeyName::Space if !cfg!(windows) && !tm.ctrl && !tm.alt => {
            printable(text).map_or(KeyAction::None, |t| KeyAction::Send(t.as_bytes().to_vec()))
        }
        KeyName::Char(c) => {
            // AltGr is Ctrl+Alt on Windows: a key that typed a character with both held typed
            // that character (`@`, `€`, `{` on many layouts). Elsewhere AltGr is no modifier the
            // window sees, and a key's text is never Ctrl's (xkb gives `x` for Ctrl+Alt+X), so
            // Ctrl+Alt is the program's.
            if cfg!(windows)
                && tm.ctrl
                && tm.alt
                && let Some(t) = printable(text)
            {
                return KeyAction::Send(t.as_bytes().to_vec());
            }
            // macOS: Option types the layout's character (`@` on many layouts, `€`, `™`), as in
            // Terminal.app by default. winit already applies Option to the logical key and its
            // text (`Char('@')` with text `@`), so the text is sent whatever the key is; Option
            // is Meta only for a key that typed nothing printable (control characters are not).
            if MAC
                && tm.alt
                && !tm.ctrl
                && let Some(t) = printable(text)
            {
                return KeyAction::Send(t.as_bytes().to_vec());
            }
            if tm.ctrl || tm.alt {
                return KeyAction::Send(input::encode_key(Key::Char(*c), tm, modes));
            }
            match printable(text) {
                Some(t) => KeyAction::Send(t.as_bytes().to_vec()),
                None => KeyAction::Send(input::encode_key(Key::Char(*c), tm, modes)),
            }
        }
        other => {
            let bytes = input::encode_key(term_key(other), tm, modes);
            if bytes.is_empty() { KeyAction::None } else { KeyAction::Send(bytes) }
        }
    }
}

/// The bytes of a paste for the program's modes.
pub fn paste(text: &str, modes: &Modes) -> Vec<u8> {
    input::encode_paste(text, modes.bracketed_paste)
}

/// Lines of scrollback one wheel notch moves.
pub const WHEEL_LINES: f32 = 3.0;

/// What the wheel does over a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wheel {
    /// Scroll the scrollback.
    Scroll,
    /// Report it to the program (it asked for the mouse).
    Report,
    /// Send arrow keys: a full-screen program on the alternate screen that did not ask for the
    /// mouse, as terminals do.
    Arrows,
}

/// What the wheel does with these modes. Shift keeps the wheel the terminal's own, also while
/// the program has the mouse.
pub fn wheel(modes: &Modes, shift: bool) -> Wheel {
    if modes.mouse != MouseMode::Off && !shift {
        Wheel::Report
    } else if modes.alt_screen && !shift {
        Wheel::Arrows
    } else {
        Wheel::Scroll
    }
}

/// Whole lines out of a wheel movement of `dy` logical px (positive: away from the user, which
/// looks back), keeping the part of a line left over in `rest` for the next movement.
pub fn wheel_lines(dy: f32, rest: &mut f32) -> i32 {
    let total = *rest + dy / mdshared_ui::host::WHEEL_LINE * WHEEL_LINES;
    let lines = total.trunc();
    *rest = total - lines;
    lines as i32
}

/// Whether the press goes to the program: it asked for the mouse and Shift is not held (Shift
/// keeps selecting the terminal's own).
pub fn mouse_to_program(modes: &Modes, shift: bool) -> bool {
    modes.mouse != MouseMode::Off && !shift
}

/// `--type` text with `\r`, `\n`, `\t`, `\e`, `\\` and `\xHH` read as the characters.
pub fn unescape(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let (byte, used): (u8, usize) = match b[i + 1] {
                b'r' => (b'\r', 2),
                b'n' => (b'\n', 2),
                b't' => (b'\t', 2),
                b'e' => (0x1b, 2),
                b'\\' => (b'\\', 2),
                b'x' if i + 4 <= b.len() => {
                    match u8::from_str_radix(std::str::from_utf8(&b[i + 2..i + 4]).unwrap_or(""), 16) {
                        Ok(v) => (v, 4),
                        Err(_) => (b'\\', 1),
                    }
                }
                _ => (b'\\', 1),
            };
            out.push(byte);
            i += used;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use Keyboard::{Classic, Claude};

    const NONE: Mods = Mods { ctrl: false, shift: false, alt: false, control: false };
    /// The program's Ctrl: the Control key, which on macOS is not the primary modifier.
    const CTRL: Mods = if MAC { Mods { control: true, ..NONE } } else { Mods { ctrl: true, ..NONE } };
    /// The window's primary modifier: Command on macOS, Ctrl elsewhere.
    const PRIMARY: Mods = Mods { ctrl: true, ..NONE };
    const SHIFT: Mods = Mods { shift: true, ..NONE };
    const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const ALTGR: Mods = Mods { alt: true, ..CTRL };

    #[test]
    fn typed_text_reads_its_escapes() {
        assert_eq!(unescape(r"dir\r"), b"dir\r");
        assert_eq!(unescape(r"\e:q\x0d"), b"\x1b:q\r");
        assert_eq!(unescape(r"a\\b\q"), b"a\\b\\q");
        assert_eq!(unescape(r"end\"), b"end\\");
    }

    fn k(name: KeyName, mods: Mods, text: Option<&str>) -> KeyAction {
        key(Some(&name), mods, text, &Modes::default(), false, Classic)
    }

    fn send(b: &[u8]) -> KeyAction {
        KeyAction::Send(b.to_vec())
    }

    #[test]
    fn typed_text_goes_to_the_program_as_utf8() {
        assert_eq!(k(KeyName::Char('a'), NONE, Some("a")), send(b"a"));
        assert_eq!(k(KeyName::Char('a'), SHIFT, Some("A")), send(b"A"));
        assert_eq!(k(KeyName::Char('\u{e9}'), NONE, Some("\u{e9}")), send("\u{e9}".as_bytes()));
        assert_eq!(k(KeyName::Space, NONE, Some(" ")), send(b" "));
        assert_eq!(key(None, NONE, Some("\u{20ac}"), &Modes::default(), false, Classic), send("\u{20ac}".as_bytes()));
        assert_eq!(key(None, NONE, None, &Modes::default(), false, Classic), KeyAction::None);
    }

    #[test]
    fn control_and_alt_make_the_bytes_of_a_vt_keyboard_and_altgr_types_its_character() {
        assert_eq!(k(KeyName::Char('c'), CTRL, Some("\u{3}")), send(b"\x03"));
        assert_eq!(k(KeyName::Char('k'), CTRL, None), send(b"\x0b"), "Ctrl+K is the program's");
        assert_eq!(k(KeyName::Char('d'), CTRL, Some("\u{4}")), send(b"\x04"));
        if MAC {
            // Option types its text and Control+Option is the window's: see the macOS test below.
            return;
        }
        assert_eq!(k(KeyName::Char('b'), ALT, Some("b")), send(b"\x1bb"));
        assert_eq!(k(KeyName::Char('x'), ALTGR, None), send(b"\x1b\x18"));
        if cfg!(windows) {
            assert_eq!(k(KeyName::Char('q'), ALTGR, Some("@")), send(b"@"));
        } else {
            // xkb: AltGr is not a modifier the window sees, and Ctrl+Alt+X's text is `x`.
            assert_eq!(k(KeyName::Char('@'), NONE, Some("@")), send(b"@"));
            assert_eq!(k(KeyName::Char('x'), ALTGR, Some("x")), send(b"\x1b\x18"));
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn a_dead_key_then_space_types_the_accent_and_a_compose_space_types_nothing_yet() {
        assert_eq!(k(KeyName::Space, NONE, Some("~")), send(b"~"));
        assert_eq!(k(KeyName::Space, SHIFT, Some("^")), send(b"^"));
        assert_eq!(k(KeyName::Space, NONE, Some(" ")), send(b" "));
        assert_eq!(k(KeyName::Space, NONE, None), KeyAction::None);
        assert_eq!(k(KeyName::Space, CTRL, Some(" ")), send(b"\0"), "Ctrl+Space is still NUL");
    }

    #[test]
    fn named_keys_follow_the_modes() {
        assert_eq!(k(KeyName::Enter, NONE, Some("\r")), send(b"\r"));
        assert_eq!(k(KeyName::Enter, ALT, None), send(b"\x1b\r"));
        assert_eq!(k(KeyName::Backspace, NONE, Some("\u{8}")), send(b"\x7f"));
        assert_eq!(k(KeyName::Tab, NONE, Some("\t")), send(b"\t"));
        assert_eq!(k(KeyName::Tab, SHIFT, None), send(b"\x1b[Z"));
        assert_eq!(k(KeyName::Escape, NONE, None), send(b"\x1b"));
        assert_eq!(k(KeyName::Up, NONE, None), send(b"\x1b[A"));
        assert_eq!(k(KeyName::Left, CTRL, None), send(b"\x1b[1;5D"));
        assert_eq!(k(KeyName::F(5), NONE, None), send(b"\x1b[15~"));
        assert_eq!(k(KeyName::Delete, NONE, None), send(b"\x1b[3~"));
        let app = Modes { app_cursor: true, ..Modes::default() };
        assert_eq!(key(Some(&KeyName::Up), NONE, None, &app, false, Classic), send(b"\x1bOA"));
        let newline = Modes { newline: true, ..Modes::default() };
        assert_eq!(key(Some(&KeyName::Enter), NONE, None, &newline, false, Classic), send(b"\r\n"));
        assert_eq!(k(KeyName::F(30), NONE, None), KeyAction::None);
    }

    /// A screen fed these rows, then the cursor put at `cursor` (row, column).
    fn screen_of(alt: bool, rows: &[&str], cursor: (usize, usize)) -> Screen {
        let mut screen = Screen::new(100, 12, 0);
        if alt {
            screen.feed(b"\x1b[?1049h");
        }
        for (i, row) in rows.iter().enumerate() {
            screen.feed(format!("\x1b[{};1H{row}", i + 1).as_bytes());
        }
        screen.feed(format!("\x1b[{};{}H", cursor.0 + 1, cursor.1 + 1).as_bytes());
        screen
    }

    #[test]
    fn shift_enter_is_claudes_only_while_its_input_box_shows_on_the_alternate_screen() {
        let rule = "─".repeat(100);
        // Claude Code 2.1.332's full-screen view (`--settings {"tui":"fullscreen"}`), recorded:
        // the input box on the alternate screen, the cursor on its second line.
        let fullscreen = [" ▐▛███▛█   Claude Code v2.1.332", "", &rule, "❯ first line", "  second line", &rule];
        let input = screen_of(true, &fullscreen, (4, 13));
        assert!(input.modes().alt_screen && claude_input_at_cursor(&input));
        assert!(keyboard_now(Claude, &input) == Claude);
        // An editor Claude Code opened on the alternate screen: classic keys.
        let editor =
            screen_of(true, &["  GNU nano 8.0   note.txt", "", "first line", "", "^G Help  ^O Write Out"], (2, 10));
        assert!(!claude_input_at_cursor(&editor));
        assert!(keyboard_now(Claude, &editor) == Classic);
        let enter = |screen: &Screen| {
            key(Some(&KeyName::Enter), SHIFT, Some("\r"), &screen.modes(), false, keyboard_now(Claude, screen))
        };
        assert_eq!(enter(&input), send(b"\x1b[13;2u"));
        assert_eq!(enter(&editor), send(b"\r"));
        // The cursor outside the box (a menu below it) on the alternate screen: classic.
        assert!(keyboard_now(Claude, &screen_of(true, &fullscreen, (8, 2))) == Classic);
        // The main screen is Claude Code's classic view: its Shift+Enter, whatever it shows.
        let classic = screen_of(false, &["some output"], (0, 3));
        assert!(keyboard_now(Claude, &classic) == Claude);
        assert_eq!(enter(&classic), send(b"\x1b[13;2u"));
        assert!(keyboard_now(Classic, &input) == Classic);
    }

    #[test]
    fn a_draft_with_rule_lines_or_taller_than_the_screen_keeps_claudes_shift_enter() {
        let rule = "─".repeat(100);
        let footer = "  ⏵⏵ auto mode on (shift+tab to cycle)";
        // A pasted table border inside the draft, the cursor under it and on it.
        let draft = [&rule, "❯ | a | b |", &rule, "  | 1 | 2 |", &rule, footer];
        assert!(claude_input_at_cursor(&screen_of(true, &draft, (3, 5))));
        assert!(claude_input_at_cursor(&screen_of(true, &draft, (2, 3))), "the cursor on the draft's own rule");
        // A draft taller than the screen: its top scrolled away, the mode line under the box.
        let tall = ["  line 50 of the draft", "  line 51", &rule, footer];
        assert!(claude_input_at_cursor(&screen_of(true, &tall, (1, 9))));
        // Not Claude Code: rule lines without its `❯` row or its mode line.
        let other = ["  a report", &rule, "  total 3", &rule, "  press q to quit"];
        assert!(!claude_input_at_cursor(&screen_of(true, &other, (2, 4))));
        // Below the box (a menu under it): nothing closes a box under the cursor.
        assert!(!claude_input_at_cursor(&screen_of(true, &[&rule, "❯ hi", &rule, "  1. Yes"], (3, 2))));
    }

    #[test]
    fn only_claude_gets_distinct_shift_enter_in_both_return_modes() {
        for newline in [false, true] {
            let modes = Modes { newline, ..Modes::default() };
            let enter = |mods, keyboard| key(Some(&KeyName::Enter), mods, Some("\r"), &modes, false, keyboard);
            let plain = send(if newline { b"\r\n" } else { b"\r" });
            assert_eq!(enter(SHIFT, Claude), send(b"\x1b[13;2u"));
            assert_eq!(enter(NONE, Claude), plain);
            assert_eq!(enter(SHIFT, Classic), plain);
            assert_eq!(enter(Mods { shift: true, ..CTRL }, Claude), enter(CTRL, Classic));
            assert_eq!(enter(Mods { shift: true, ..ALT }, Claude), enter(ALT, Classic));
        }
    }

    #[test]
    fn the_window_keeps_its_few_shortcuts_and_the_copy_and_paste_keys() {
        assert_eq!(k(KeyName::Tab, PRIMARY, None), KeyAction::Command(actions::NEXT_TAB));
        assert_eq!(k(KeyName::Tab, CTRL_SHIFT, None), KeyAction::Command(actions::PREV_TAB));
        assert_eq!(k(KeyName::Char('w'), CTRL_SHIFT, None), KeyAction::Command(actions::CLOSE_TAB));
        assert_eq!(k(KeyName::Char('t'), CTRL_SHIFT, None), KeyAction::Command(actions::NEW_SHELL));
        assert_eq!(k(KeyName::Char('k'), CTRL_SHIFT, None), KeyAction::Command(actions::PALETTE));
        assert_eq!(k(KeyName::Char('p'), CTRL_SHIFT, None), KeyAction::Command(actions::SWITCHER));
        assert_eq!(k(KeyName::Char('p'), CTRL, None), send(b"\x10"));
        assert_eq!(k(KeyName::Char('f'), CTRL_SHIFT, None), KeyAction::Find);
        assert_eq!(k(KeyName::Char('f'), CTRL, None), send(b"\x06"), "Ctrl+F stays the program's");
        assert_eq!(k(KeyName::Char('e'), CTRL_SHIFT, None), KeyAction::Command(actions::SESSION_VIEW));
        assert_eq!(k(KeyName::Char('w'), CTRL, Some("\u{17}")), send(b"\x17"), "Ctrl+W is the program's");
        assert_eq!(k(KeyName::Char('c'), CTRL_SHIFT, None), KeyAction::Copy);
        assert_eq!(k(KeyName::Char('v'), CTRL_SHIFT, None), KeyAction::Paste);
        assert_eq!(k(KeyName::Char('v'), PRIMARY, None), KeyAction::Paste);
        // Ctrl+C (Command+C on macOS) copies a selection; Ctrl+C is the program's interrupt
        // without one.
        assert_eq!(key(Some(&KeyName::Char('c')), PRIMARY, None, &Modes::default(), true, Classic), KeyAction::Copy);
        assert_eq!(key(Some(&KeyName::Char('c')), CTRL, None, &Modes::default(), false, Classic), send(b"\x03"));
    }

    /// macOS: Command is the window's and never the program's, Control is the program's Ctrl
    /// (Control+V is Claude Code's picture paste), and Option types its character.
    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_mac_command_is_the_windows_control_the_programs_and_option_types() {
        assert_eq!(k(KeyName::Char('c'), PRIMARY, None), KeyAction::None, "nothing selected, nothing sent");
        assert_eq!(k(KeyName::Char('f'), PRIMARY, None), KeyAction::Find);
        assert_eq!(k(KeyName::Char('q'), PRIMARY, Some("q")), KeyAction::None);
        assert_eq!(k(KeyName::Left, PRIMARY, None), KeyAction::None);
        assert_eq!(k(KeyName::Char('v'), CTRL, None), send(b"\x16"));
        assert_eq!(k(KeyName::Char('c'), CTRL, None), send(b"\x03"));
        assert_eq!(k(KeyName::Char('@'), ALT, Some("@")), send(b"@"), "winit's real shape: key and text agree");
        assert_eq!(k(KeyName::Char('∫'), ALT, Some("∫")), send("∫".as_bytes()));
        assert_eq!(k(KeyName::Char('l'), ALT, Some("@")), send(b"@"));
        assert_eq!(
            k(KeyName::Char('Ò'), Mods { shift: true, ..ALT }, Some("Ò")),
            send("Ò".as_bytes()),
            "Option+Shift types too"
        );
        assert_eq!(k(KeyName::Char('['), ALT, Some("\x1b")), send(b"\x1b["), "a control text is not typed");
        assert_eq!(k(KeyName::Char('b'), ALT, None), send(b"\x1bb"), "Option is Meta when it types nothing");
    }

    #[test]
    fn shift_page_keys_scroll_the_scrollback_except_on_the_alternate_screen() {
        assert_eq!(k(KeyName::PageUp, SHIFT, None), KeyAction::Page(1));
        assert_eq!(k(KeyName::PageDown, SHIFT, None), KeyAction::Page(-1));
        assert_eq!(k(KeyName::PageUp, NONE, None), send(b"\x1b[5~"));
        let alt = Modes { alt_screen: true, ..Modes::default() };
        assert_eq!(key(Some(&KeyName::PageUp), SHIFT, None, &alt, false, Classic), send(b"\x1b[5;2~"));
    }

    #[test]
    fn a_paste_is_bracketed_when_the_program_asked() {
        assert_eq!(paste("a\r\nb", &Modes::default()), b"a\rb");
        let br = Modes { bracketed_paste: true, ..Modes::default() };
        assert_eq!(paste("x\n", &br), b"\x1b[200~x\r\x1b[201~");
    }

    #[test]
    fn the_wheel_scrolls_reports_or_sends_arrows_by_the_modes() {
        let plain = Modes::default();
        let alt = Modes { alt_screen: true, ..plain };
        let mouse = Modes { mouse: MouseMode::Press, ..plain };
        let both = Modes { mouse: MouseMode::Drag, alt_screen: true, ..plain };
        assert_eq!(wheel(&plain, false), Wheel::Scroll);
        assert_eq!(wheel(&alt, false), Wheel::Arrows);
        assert_eq!(wheel(&mouse, false), Wheel::Report);
        assert_eq!(wheel(&both, false), Wheel::Report);
        assert_eq!(wheel(&mouse, true), Wheel::Scroll);
        assert_eq!(wheel(&alt, true), Wheel::Scroll);
        assert!(mouse_to_program(&mouse, false));
        assert!(!mouse_to_program(&mouse, true));
        assert!(!mouse_to_program(&plain, false));
    }

    #[test]
    fn a_notch_is_three_lines_and_touchpad_fractions_add_up() {
        let mut rest = 0.0;
        assert_eq!(wheel_lines(mdshared_ui::host::WHEEL_LINE, &mut rest), 3);
        assert_eq!(wheel_lines(-2.0 * mdshared_ui::host::WHEEL_LINE, &mut rest), -6);
        let mut rest = 0.0;
        let step = mdshared_ui::host::WHEEL_LINE / 9.0;
        let got: i32 = (0..9).map(|_| wheel_lines(step, &mut rest)).sum();
        assert_eq!(got, 3);
    }
}
