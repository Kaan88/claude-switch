//! One terminal of a tab: the program in its pseudo-terminal (`mdshared_pty`), the screen its
//! output is fed into (`mdshared_term`), and what the window keeps of how it is looked at: the
//! scroll offset, the selection, a press that is being reported to the program. No drawing and
//! no events here; [`crate::termapp`] does those.

use std::io;
use std::ops::Range;
use std::path::Path;

use claude_switch_core::Launch;
use mdshared_pty::{Command, Exit, Pty};
use mdshared_term::{MouseButton, Point, Screen, Selection, SelectionKind};
use mdshared_ui::termview::View;

use crate::termkeys::Keyboard;

/// Lines of scrollback a terminal keeps.
pub const SCROLLBACK: usize = 10_000;
/// The size a terminal starts at before the window has laid one out.
pub const FIRST_SIZE: (u16, u16) = (100, 30);

/// The command a terminal tab runs for a launch: its program, arguments, folder and
/// environment, in that order; the environment's removals first, so that a variable that is both
/// removed and set ends up set.
pub fn command(launch: &Launch) -> Command {
    command_with_removals(launch, None, claude_switch_core::launch::child_removals(launch))
}

/// As [`command`], but runs `exec_program` when a pinned execution path was prepared on Unix.
pub fn command_with_exec(launch: &Launch, exec_program: Option<&Path>) -> Command {
    command_with_removals(launch, exec_program, claude_switch_core::launch::child_removals(launch))
}

/// Claude sessions and handovers may launch bare `claude` or an absolute native executable.
pub fn is_claude_program(program: &Path) -> bool {
    program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("claude"))
}

fn command_with_removals(
    launch: &Launch,
    exec_program: Option<&Path>,
    removals: impl IntoIterator<Item = std::ffi::OsString>,
) -> Command {
    let mut c = Command::new(exec_program.unwrap_or(&launch.program)).args(&launch.args);
    if let Some(dir) = &launch.cwd {
        c = c.cwd(dir);
    }
    for name in removals {
        c = c.env_remove(name);
    }
    for (k, v) in &launch.env {
        c = c.env(k, v);
    }
    if crate::cc_update::own::is_own(&launch.program) {
        let (name, value) = crate::cc_update::own::NO_SELF_UPDATE;
        c = c.env(name, value);
    }
    c
}

/// The line written under a program's last output when it has ended.
pub fn ended_line(exit: Exit) -> String {
    let code = match exit.code {
        Some(c) if c > 0xFFFF => format!("0x{c:08X}"),
        Some(c) => c.to_string(),
        None => exit.signal.map_or_else(|| "?".to_string(), |s| format!("signal {s}")),
    };
    format!("[ended with code {code} - press Enter to close]")
}

/// What one look at a terminal's program found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pumped {
    /// Output arrived (and was fed to the screen).
    pub output: bool,
    /// The program set a new title.
    pub title: Option<String>,
    /// The program ended in this look.
    pub ended: bool,
    /// The output left the cursor somewhere else or looking different ([`CursorMark`]).
    pub cursor_moved: bool,
}

/// Text whose characters are more than one `char`: an accent of its own, a thumb with a skin tone,
/// a family of three and a heart in its emoji form. They take the columns 3, 5 and 6, 8 and 9,
/// 11 and 12.
#[cfg(test)]
pub const JOINED: &str = "cafe\u{301} \u{1f44d}\u{1f3fd} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{2764}\u{fe0f}";

/// Appends the character that starts in column `col` of `line`, whole: its `char` and what joined
/// it (an accent, a skin tone, `U+FE0F`, the next emoji of a family). Nothing for the second cell
/// of a wide character.
pub fn push_char(out: &mut String, line: &mdshared_term::Line, col: usize) {
    let cell = line.cell(col);
    if !cell.is_spacer() {
        out.push(cell.ch);
        out.push_str(line.marks(col));
    }
}

/// The columns `line` uses, up to and with its last one that `blank` does not say is empty: a wide
/// character with its second cell, and a blank with a mark on it (`" \u{301}"`), which draws
/// something.
pub fn used_cols(line: &mdshared_term::Line, blank: impl Fn(&mdshared_term::Cell) -> bool) -> usize {
    let last = (0..line.len()).rfind(|&col| !blank(&line.cell(col)) || !line.marks(col).is_empty());
    let end = last.map_or(0, |col| col + 1);
    if end < line.len() && line.cell(end).is_spacer() { end + 1 } else { end }
}

/// What a cursor's blink restarts on: where the cursor is (its absolute line, so output that
/// scrolls under a cursor parked on the last row counts), how it looks, which screen it is on,
/// and the cell it covers. A program that repaints elsewhere and puts the cursor back where it
/// was, as Claude Code's elapsed-time counter does every second while it works, leaves the mark
/// as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorMark {
    line: u64,
    cursor: mdshared_term::Cursor,
    alt_screen: bool,
    cell: Option<mdshared_term::Cell>,
    /// A digest of what joined that cell's character (an accent, a skin tone).
    marks: u64,
}

impl CursorMark {
    pub fn of(screen: &Screen) -> CursorMark {
        use std::hash::{Hash, Hasher};
        let cursor = screen.cursor();
        let mut marks = std::hash::DefaultHasher::new();
        screen.line(cursor.row).map_or("", |line| line.marks(cursor.col)).hash(&mut marks);
        CursorMark {
            line: screen.screen_start() + cursor.row as u64,
            cursor,
            alt_screen: screen.modes().alt_screen,
            cell: (cursor.row < screen.rows() && cursor.col < screen.cols())
                .then(|| screen.cell(cursor.row, cursor.col)),
            marks: marks.finish(),
        }
    }
}

pub struct Term {
    /// `None` for a terminal with no program (the tests').
    pub pty: Option<Pty>,
    /// Wall clock immediately before spawning the process, for dating transcript evidence.
    pub started_ms: i64,
    /// Set by the launch executable, not the title, transcript, or terminal output.
    pub keyboard: Keyboard,
    pub screen: Screen,
    /// How many lines back into the scrollback the view looks.
    pub scroll: usize,
    pub selection: Option<Selection>,
    /// A drag that selects is held.
    pub selecting: bool,
    /// A press reported to the program is held, and the last cell reported.
    pub reported: Option<MouseButton>,
    pub last_cell: Option<(usize, usize)>,
    /// The part of a wheel line not yet scrolled.
    pub wheel_rest: f32,
    /// How the program ended, once it has and its last output is on the screen.
    pub ended: Option<Exit>,
    /// When it ended (`finish`). The saved tabs keep an ended tab only for a while after this.
    pub ended_at: Option<std::time::Instant>,
    pub ended_lines: Range<u64>,
    /// The find bar, while it is open (`termfind`).
    pub find: Option<crate::termfind::Find>,
    /// Counts output and resizes, so that a search knows when to look again.
    pub changes: u64,
    /// The tab's program when it is not in this terminal: a stream tab's Claude Code
    /// (`stream_tab`). [`Term::running`] and [`Term::pid`] answer for it, so every check of
    /// "the tab's program runs" holds for a stream tab too.
    pub program: Option<std::sync::Arc<dyn claude_switch_stream::child::Link + Sync>>,
    /// Keeps a private Unix snapshot directory alive while the terminal tab runs.
    _own_snapshot: Option<crate::cc_update::own::SnapshotCleanup>,
}

impl Term {
    /// Starts `launch` in a terminal of `cols` by `rows`, executing the pinned private object
    /// when `launch.program` is Switch's checked Claude Code copy.
    pub fn spawn_launch(
        launch: &Launch,
        size: (u16, u16),
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Term> {
        let started_ms = claude_switch_core::usage::now_ms() as i64;
        let own_guard = crate::cc_update::own::guard_spawn(&launch.program)?;
        let spawn_cmd = command_with_exec(launch, own_guard.as_ref().and_then(|g| g.exec_path()));
        let pty = Pty::spawn(&spawn_cmd, size.0, size.1, wake)?;
        let mut t = Term::for_command(&command(launch), size);
        t.pty = Some(pty);
        t.started_ms = started_ms;
        t._own_snapshot = own_guard.and_then(|g| g.into_snapshot_cleanup());
        Ok(t)
    }

    /// Starts `command` in a terminal of `cols` by `rows`. `wake` is called from another thread
    /// on output and at the end.
    pub fn spawn(command: &Command, size: (u16, u16), wake: impl Fn() + Send + Sync + 'static) -> io::Result<Term> {
        let started_ms = claude_switch_core::usage::now_ms() as i64;
        let own_guard = crate::cc_update::own::guard_spawn(Path::new(command.program()))?;
        if own_guard.as_ref().and_then(|g| g.exec_path()).is_some() {
            return Err(io::Error::other(
                "Switch's Claude Code requires a launch specification to execute its pinned binary",
            ));
        }
        let pty = Pty::spawn(command, size.0, size.1, wake)?;
        let mut t = Term::for_command(command, size);
        t.pty = Some(pty);
        t.started_ms = started_ms;
        t._own_snapshot = own_guard.and_then(|g| g.into_snapshot_cleanup());
        Ok(t)
    }

    /// A screen with the launched command's input conventions, before attaching the PTY.
    pub fn for_command(command: &Command, size: (u16, u16)) -> Self {
        let mut term = Self::empty(size);
        if is_claude_program(Path::new(command.program())) {
            term.keyboard = Keyboard::Claude;
        }
        term
    }

    /// A terminal with no program behind it.
    pub fn empty(size: (u16, u16)) -> Term {
        Term {
            pty: None,
            started_ms: 0,
            keyboard: Keyboard::Classic,
            screen: Screen::new(size.0.into(), size.1.into(), SCROLLBACK),
            scroll: 0,
            selection: None,
            selecting: false,
            reported: None,
            last_cell: None,
            wheel_rest: 0.0,
            ended: None,
            ended_at: None,
            ended_lines: 0..0,
            find: None,
            changes: 0,
            program: None,
            _own_snapshot: None,
        }
    }

    /// The program runs (closing the tab ends it).
    pub fn running(&self) -> bool {
        self.ended.is_none()
            && (self.pty.as_ref().is_some_and(Pty::running) || self.program.as_ref().is_some_and(|p| p.running()))
    }

    /// The program's process id: the terminal's, or the stream tab's Claude Code.
    pub fn pid(&self) -> Option<u32> {
        self.pty.as_ref().map(Pty::pid).or_else(|| self.program.as_ref().and_then(|p| p.pid()))
    }

    /// Bytes for the program; nothing once it has ended.
    pub fn write(&self, bytes: &[u8]) {
        if self.ended.is_some() {
            return;
        }
        if let Some(p) = &self.pty {
            let _ = p.write(bytes);
        }
    }

    /// Takes the program's output into the screen, answers what it asked, and notes its end.
    pub fn pump(&mut self) -> Pumped {
        let mut out = Pumped::default();
        let Some(pty) = &mut self.pty else { return out };
        let bytes = pty.take_output();
        let exit = pty.exit();
        if !bytes.is_empty() {
            out.cursor_moved = self.feed_marked(&bytes);
            out.output = true;
            let reply = self.screen.take_reply();
            self.write(&reply);
        }
        if let Some(title) = self.screen.take_title() {
            out.title = Some(title);
        }
        if self.ended.is_none()
            && let Some(exit) = exit
        {
            self.finish(exit);
            out.ended = true;
            out.output = true;
        }
        out
    }

    pub fn finish(&mut self, exit: Exit) {
        self.ended = Some(exit);
        self.ended_at = Some(std::time::Instant::now());
        self.stop_pointer();
        let line = ended_line(exit);
        let line_count = line.len().div_ceil(self.screen.cols()) as u64;
        // Force normal wrapping for the app-owned notice, and hide the cursor after it.
        self.screen.feed(format!("\x1b[0m\x1b[?7h\r\n{line}\x1b[?25l").as_bytes());
        let end = self.screen.screen_start() + self.screen.cursor().row as u64 + 1;
        self.ended_lines = end.saturating_sub(line_count)..end;
    }

    /// [`feed`](Self::feed), saying whether the cursor's [`CursorMark`] changed.
    pub fn feed_marked(&mut self, bytes: &[u8]) -> bool {
        let before = CursorMark::of(&self.screen);
        self.feed(bytes);
        before != CursorMark::of(&self.screen)
    }

    /// Feeds output to the screen, keeping a view that looks back on the same lines and
    /// dropping a selection whose text was rewritten.
    pub fn feed(&mut self, bytes: &[u8]) {
        let before = self.screen.screen_start();
        self.screen.feed(bytes);
        self.changes += 1;
        if self.scroll > 0 {
            let moved = self.screen.screen_start().saturating_sub(before) as usize;
            self.scroll = (self.scroll + moved).min(self.screen.scrollback_len());
        }
        if let Some(sel) = &mut self.selection
            && !sel.is_empty()
            && !sel.follow(&self.screen)
        {
            self.selection = None;
            self.selecting = false;
        }
    }

    /// A new size for the screen and the program. True when it changed.
    pub fn resize(&mut self, cols: usize, rows: usize) -> bool {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if (cols, rows) == (self.screen.cols(), self.screen.rows()) {
            return false;
        }
        let cursor_line = self.screen.screen_start() + self.screen.cursor().row as u64;
        self.screen.resize(cols, rows);
        self.changes += 1;
        if !self.ended_lines.is_empty() {
            // The alternate screen can discard top rows rather than preserving their absolute IDs.
            let delta = cursor_line.saturating_sub(self.screen.screen_start() + self.screen.cursor().row as u64);
            self.ended_lines = self.ended_lines.start.saturating_sub(delta)..self.ended_lines.end.saturating_sub(delta);
        }
        if let Some(p) = &mut self.pty {
            let _ = p.resize(cols.min(u16::MAX as usize) as u16, rows.min(u16::MAX as usize) as u16);
        }
        self.scroll = self.scroll.min(self.screen.scrollback_len());
        if let Some(sel) = &mut self.selection
            && !sel.clip(&self.screen)
        {
            self.selection = None;
        }
        true
    }

    /// Scrolls the view by `lines`, back into the scrollback for positive ones.
    pub fn scroll_by(&mut self, lines: i32) {
        let max = self.screen.scrollback_len() as i64;
        self.scroll = (self.scroll as i64 + i64::from(lines)).clamp(0, max) as usize;
    }

    /// The view to draw it with.
    pub fn view(&self, focused: bool) -> View {
        View::new().scrolled(self.scroll).focused(focused)
    }

    /// Extend the drag, reporting only changes to the cells the view highlights.
    pub fn extend_selection(&mut self, at: Point) -> bool {
        let Some(sel) = &mut self.selection else { return false };
        let extent = |s: &Selection| (!s.is_empty()).then(|| s.range());
        let before = extent(sel);
        sel.extend(&self.screen, at);
        before != extent(sel)
    }

    /// Tab switches can lose the matching mouse-up; end any drag on the original tab.
    pub fn stop_pointer(&mut self) {
        self.selecting = false;
        if let (Some(button), Some((row, col))) = (self.reported.take(), self.last_cell.take()) {
            let ev = mdshared_term::MouseEvent {
                kind: mdshared_term::MouseKind::Release,
                button: Some(button),
                col,
                row,
                mods: mdshared_term::Mods::NONE,
            };
            if let Some(bytes) = mdshared_term::input::encode_mouse(ev, &self.screen.modes()) {
                self.write(&bytes);
            }
        }
    }

    /// The selected text, when something is selected.
    pub fn selected_text(&self) -> Option<String> {
        self.selection.filter(|s| !s.is_empty()).map(|s| s.text(&self.screen)).filter(|t| !t.is_empty())
    }

    /// Consume the highlight and distinguish selected blank cells (`Some("")`) from no selection.
    pub fn take_selected_text(&mut self, single_line: bool) -> Option<String> {
        self.selecting = false;
        let selection = self.selection.take().filter(|s| !s.is_empty())?;
        let mut text = selection.text(&self.screen);
        if single_line && selection.kind() == SelectionKind::Stream {
            text.retain(|c| c != '\n');
        }
        Some(text)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use claude_switch_core::Place;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// Claude Code 2.1.332's idle prompt in its classic renderer: the cursor after `❯ ` on row 11.
    pub(crate) const PROMPT: &[u8] =
        b"\x1b[2J\x1b[7;3H! sleep 12\x1b[8;5HRunning\xe2\x80\xa6 (0s)\x1b[11;1H\xe2\x9d\xaf\xc2\xa0\x1b[11;3H";
    /// What it then writes about once a second while it works (recorded through ConPTY): the
    /// counter, two rows above, and the cursor put back where it was.
    pub(crate) const COUNTER: &[u8] = b"\x1b[?25l\x1b[38;2;153;153;153m\x1b[8;16H3\x1b[11;3H\x1b[?25h\x1b[m";

    #[test]
    fn the_cursor_mark_ignores_a_repaint_that_puts_the_cursor_back() {
        let mut t = Term::empty((100, 30));
        assert!(t.feed_marked(PROMPT));
        assert!(!t.feed_marked(COUNTER), "a repaint around a parked cursor");
        assert!(!t.feed_marked("\x1b]0;\u{25d0} Claude Code\x07".as_bytes()), "a title");
        assert!(t.feed_marked(b"h"), "an echoed key");
        assert!(t.feed_marked(b"\x1b[?25l"), "hidden");
        assert!(t.feed_marked(b"\x1b[?25h"), "shown again");
        assert!(t.feed_marked(b"\x1b[6 q"), "a new shape");
        assert!(t.feed_marked(b"i\x08"), "the cell under it");
        assert!(!t.feed_marked(b"\x1b7\x1b[1;1Hx\x1b8"), "saved and restored");
        t.feed("e\u{301}\x08".as_bytes());
        assert!(t.feed_marked("e\u{300}\x08".as_bytes()), "only the accent of the cell under it");
        assert!(!t.feed_marked("e\u{300}\x08".as_bytes()), "the same accent again");
        // Output that scrolls under a cursor parked on the last row.
        t.feed(b"\x1b[30;1H");
        assert!(t.feed_marked(b"\r\n"));
        assert!(t.feed_marked(b"\x1b[?1049h"), "the alternate screen");
    }

    #[test]
    fn a_launch_becomes_the_command_with_its_program_arguments_folder_and_environment() {
        let mut env = BTreeMap::new();
        env.insert("CLAUDE_CONFIG_DIR".to_string(), r"C:\a\cli".to_string());
        let l = Launch {
            program: "claude".into(),
            args: vec!["--resume".into(), "abc def".into()],
            cwd: Some(PathBuf::from(r"C:\work\my project")),
            env,
            env_remove: vec!["ANTHROPIC_API_KEY".into(), "CLAUDECODE".into()],
            place: Place::Terminal,
            label: "main · x · Resume".into(),
        };
        let want = Command::new("claude")
            .arg("--resume")
            .arg("abc def")
            .cwd(r"C:\work\my project")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDECODE")
            .env("CLAUDE_CONFIG_DIR", r"C:\a\cli");
        assert_eq!(command_with_removals(&l, None, l.env_remove.iter().map(std::ffi::OsString::from)), want);
        let bare = Launch { cwd: None, env: BTreeMap::new(), env_remove: Vec::new(), args: Vec::new(), ..l };
        assert_eq!(command_with_removals(&bare, None, []), Command::new("claude"));
    }

    #[test]
    fn the_last_line_says_how_the_program_ended() {
        assert_eq!(ended_line(Exit { code: Some(0), signal: None }), "[ended with code 0 - press Enter to close]");
        assert_eq!(ended_line(Exit { code: Some(3), signal: None }), "[ended with code 3 - press Enter to close]");
        assert_eq!(
            ended_line(Exit { code: Some(0xC000_013A), signal: None }),
            "[ended with code 0xC000013A - press Enter to close]"
        );
    }

    #[test]
    fn a_view_scrolled_back_stays_on_its_lines_while_output_comes() {
        let mut t = Term::empty((20, 4));
        for i in 0..10 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        t.scroll_by(3);
        let top = t.view(true).top_line(&t.screen);
        t.feed(b"more\r\nand more\r\n");
        assert_eq!(t.view(true).top_line(&t.screen), top);
        t.scroll_by(-100);
        assert_eq!(t.scroll, 0);
        t.scroll_by(1000);
        assert_eq!(t.scroll, t.screen.scrollback_len());
    }

    #[test]
    fn a_resize_changes_the_screen_once_and_a_terminal_without_a_program_is_not_running() {
        let mut t = Term::empty((20, 4));
        assert!(!t.running());
        assert!(t.resize(30, 5));
        assert!(!t.resize(30, 5));
        assert_eq!((t.screen.cols(), t.screen.rows()), (30, 5));
        assert_eq!(t.pump(), Pumped::default());
    }

    #[test]
    fn a_drag_reports_only_changes_to_selected_cells() {
        use mdshared_term::SelectionKind;

        let mut t = Term::empty((20, 4));
        t.feed(b"one two\r\nnext");
        let row = t.screen.screen_start();
        let p = |col| Point::new(row, col);
        assert!(!t.extend_selection(p(1)));
        t.selection = Some(Selection::start(&t.screen, p(0), SelectionKind::Stream, 1));
        assert!(!t.extend_selection(p(0)));
        assert!(t.extend_selection(p(1)));
        assert!(!t.extend_selection(p(1)));
        assert!(t.extend_selection(p(0)));
        t.selection = Some(Selection::start(&t.screen, p(0), SelectionKind::Stream, 2));
        assert!(!t.extend_selection(p(2)));
        assert!(t.extend_selection(p(4)));
        assert!(!t.extend_selection(p(6)));
        t.selection = Some(Selection::start(&t.screen, p(0), SelectionKind::Stream, 3));
        assert!(!t.extend_selection(p(6)));
        assert!(t.extend_selection(Point::new(row + 1, 0)));
    }

    #[test]
    fn a_block_drag_can_change_its_endpoint_without_changing_its_highlight() {
        use mdshared_term::SelectionKind;

        let mut t = Term::empty((10, 4));
        t.feed(b"aa bb ccccd xx");
        let row = t.screen.screen_start();
        t.selection = Some(Selection::start(&t.screen, Point::new(row, 6), SelectionKind::Block, 2));
        let before = t.selection;
        // The anchor word wraps. The adjacent word is already inside the block's rectangle.
        assert!(!t.extend_selection(Point::new(row, 3)));
        assert_ne!(before, t.selection, "the drag still tracked the new endpoint");
        assert!(t.extend_selection(Point::new(row + 1, 7)));
    }

    #[test]
    fn losing_the_tab_ends_a_drag_without_erasing_its_selection() {
        let mut term = Term::empty((10, 3));
        let at = Point::new(term.screen.screen_start(), 0);
        term.selection = Some(Selection::start(&term.screen, at, mdshared_term::SelectionKind::Stream, 1));
        term.selecting = true;
        term.reported = Some(MouseButton::Left);
        term.last_cell = Some((0, 0));
        term.stop_pointer();
        assert!(term.selection.is_some() && !term.selecting);
        assert_eq!((term.reported, term.last_cell), (None, None));
    }
}
