use claude_switch_core::config::Remote;
use mdshared_ui::settings::{Row, Value};

use super::Settings;
use crate::dialogs::Dialog;
use crate::remote;
use crate::state::AppState;

pub(super) const NAME: &str = "Remote";
pub(super) const ENABLED: u32 = 16000;
pub(super) const PORT: u32 = 16001;
pub(super) const HOSTNAME: u32 = 16002;
pub(super) const TEAM: u32 = 16003;
pub(super) const AUD: u32 = 16004;
pub(super) const EMAILS: u32 = 16005;

const SWITCH: &str = "Phone view";
const FIELDS: [(u32, &str); 5] =
    [(PORT, "Local port"), (HOSTNAME, "Hostname"), (TEAM, "Team domain"), (AUD, "App AUD"), (EMAILS, "Your email")];
pub(crate) const NOT_SAVED: &str = "Settings › Remote was not saved";

pub(super) fn owns(id: u32) -> bool {
    (ENABLED..=EMAILS).contains(&id)
}

/// What is typed in a field. Half of a value can be another one, and half of an address somebody
/// else's, so it is neither used nor saved, where another window would find it, before it is
/// entered: with Enter, or by leaving the field ([`left`]).
pub(super) struct Draft {
    id: u32,
    text: String,
    /// The value when the typing began: another window can save another one meanwhile.
    from: String,
}

fn field(settings: &mut Remote, id: u32) -> &mut String {
    match id {
        PORT => &mut settings.port,
        HOSTNAME => &mut settings.hostname,
        TEAM => &mut settings.team_domain,
        AUD => &mut settings.audience,
        _ => &mut settings.emails,
    }
}

fn label(id: u32) -> &'static str {
    FIELDS.iter().find(|field| field.0 == id).map_or("", |field| field.1)
}

/// Why `text` cannot be right. Only the addresses can be emptied: then nobody may read. Without
/// one of the others there is no phone view, which is what the switch is for.
fn wrong(id: u32, text: &str) -> Option<&'static str> {
    match id {
        PORT => remote::port(text).err(),
        HOSTNAME => remote::hostname(text).err(),
        TEAM => remote::team(text).err(),
        AUD => remote::audience(text).err(),
        _ if text.trim().is_empty() => None,
        _ => remote::addresses(text).err(),
    }
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    rows_with(st, None)
}

fn rows_with(st: &AppState, draft: Option<&Draft>) -> Vec<Row> {
    const SAVING: &str = "Saving. It counts once it is saved.";
    let (mut here, mut saved) = st.remote_shown();
    let help = if here.enabled == saved.enabled {
        st.remote.error.as_deref().unwrap_or("Read-only access to native tabs through Cloudflare Access.")
    } else {
        SAVING
    };
    let mut rows = vec![Row::toggle(ENABLED, SWITCH, here.enabled).help(help)];
    rows.extend(FIELDS.map(|(id, label)| {
        let value = field(&mut here, id);
        let (text, help) = match draft.filter(|draft| draft.id == id) {
            Some(draft) => (&draft.text, "Press Enter or leave the field to use it."),
            None if value != field(&mut saved, id) => (&*value, SAVING),
            None if id == EMAILS => (&*value, "Nobody else can read. Separate with commas."),
            None => (&*value, ""),
        };
        Row::text(id, label, text.clone()).help(help)
    }));
    rows
}

pub(super) fn apply(st: &mut AppState, id: u32, value: Value) {
    if st.config_damaged || st.source.is_demo() {
        return;
    }
    match value {
        Value::Bool(enabled) => {
            st.change_remote(|remote| &mut remote.enabled, enabled);
        }
        Value::Text(text) => {
            let shown = field(&mut st.remote_shown().0, id).clone();
            // Typed back to what it was, it is no edit.
            if let Some(Dialog::Settings(page)) = &mut st.dialog {
                let from = page.draft.take().filter(|draft| draft.id == id).map(|draft| draft.from);
                let from = from.unwrap_or(shown);
                page.draft = (text != from).then_some(Draft { id, text, from });
            }
        }
        _ => return,
    }
    refresh(st);
}

/// Whether one of the fields has the keyboard.
pub(crate) fn typing(page: &Settings) -> bool {
    page.focused_text_id().is_some_and(owns)
}

/// Saves what is typed, and the server follows. What another window saved in that field meanwhile
/// stays, and what cannot be right is not saved: both are said, with what was typed.
pub(crate) fn enter(st: &mut AppState) {
    let Some(Dialog::Settings(page)) = &mut st.dialog else { return };
    let Some(Draft { id, text, from }) = page.draft.take() else { return };
    let here = field(&mut st.remote_shown().0, id).clone();
    if !st.config_damaged && here != text {
        let why = if here != from {
            Some(format!("Another window changed it to \"{here}\" while you were typing. That one is used."))
        } else {
            wrong(id, &text).map(str::to_owned)
        };
        match why {
            Some(why) => st.error(&format!("{} was not changed", label(id)), format!("{why} You typed \"{text}\".")),
            None => st.change_remote(|remote| field(remote, id), text),
        }
    }
    refresh(st);
}

/// After whatever can have taken the keyboard from the field: that enters what is typed there. An
/// end of Settings that does not take it first, as Escape, drops it with the window.
pub(crate) fn left(st: &mut AppState) {
    let Some(Dialog::Settings(page)) = &st.dialog else { return };
    if page.draft.as_ref().is_some_and(|draft| !page.edits(draft.id)) {
        enter(st);
    } else if page.remote_stale {
        refresh(st);
    }
}

/// Says what was `entered` over the values `before` it and is not in the settings now that a save
/// has ended, `why` it was refused, and what is used instead.
pub(crate) fn say_not_saved(st: &mut AppState, before: &Remote, entered: &Remote, why: Option<String>) {
    let (mut before, mut entered, mut used) = (before.clone(), entered.clone(), st.config.remote.clone());
    let mut said: Vec<String> = why.into_iter().collect();
    let reasons = said.len();
    if entered.enabled != before.enabled && used.enabled != entered.enabled {
        said.push(format!("{SWITCH} is still {}.", if used.enabled { "on" } else { "off" }));
    }
    for (id, label) in FIELDS {
        let (before, entered, used) = (field(&mut before, id), field(&mut entered, id), field(&mut used, id));
        if entered == before || entered == used {
            continue;
        }
        said.push(format!("{label} is still \"{used}\", you typed \"{entered}\"."));
        // What is typed there by now goes on from the value that stayed, but not over another
        // window's: entering it says so.
        if used == before
            && let Some(Dialog::Settings(page)) = &mut st.dialog
            && let Some(draft) = page.draft.as_mut().filter(|draft| draft.id == id && draft.from == *entered)
        {
            draft.from.clone_from(used);
        }
    }
    if said.len() > reasons {
        let text = said.join(" ");
        st.remote.refused_at_exit = st.quit.then(|| text.clone());
        st.error(NOT_SAVED, text);
    }
}

/// Shows the settings, and why nothing listens, as they are now, or once the button is up
/// ([`left`]).
pub(crate) fn refresh(st: &mut AppState) {
    let rows = match &st.dialog {
        Some(Dialog::Settings(page)) => rows_with(st, page.draft.as_ref()),
        _ => return,
    };
    if let Some(Dialog::Settings(page)) = &mut st.dialog
        && page.category() == NAME
    {
        page.remote_stale = page.held();
        if !page.remote_stale {
            page.form.set_rows(rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::time::{Duration, Instant};

    use claude_switch_core::{Roots, config};
    use mdshared_ui::keys::KeyName;

    use super::*;
    use crate::source::Source;

    /// Windows on one settings file, where me@example.co may read.
    struct Windows {
        roots: Roots,
        now: Instant,
        _scratch: crate::testing::Scratch,
    }

    impl Windows {
        fn new() -> Self {
            let scratch = crate::testing::Scratch::new("cs-remote-address");
            let folder = scratch.to_path_buf();
            let roots = Roots { home: folder.clone(), appdata: folder };
            let mut saved = config::load(&roots);
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
            saved.remote = config::Remote {
                enabled: true,
                port: port.to_string(),
                hostname: "switch.example.test".into(),
                team_domain: "team.cloudflareaccess.com".into(),
                audience: "switch-app".into(),
                emails: "me@example.co".into(),
            };
            config::save(&roots, &saved).unwrap();
            Self { roots, now: Instant::now(), _scratch: scratch }
        }

        fn open(&self) -> AppState {
            let mut st = AppState::new(Source::Real(self.roots.clone()), None, Default::default());
            st.configure_remote();
            st
        }

        fn on_disk(&self) -> String {
            config::saved_remote(&self.roots).unwrap().emails
        }

        /// Time for `st` to read what is saved, and for more than the pause after a typed key.
        fn pause(&mut self, st: &mut AppState) {
            for _ in 0..3 {
                self.now += Duration::from_secs(10);
                st.remote_tick(self.now);
            }
        }

        /// `emails` may read by this window and by the file, and by nothing else.
        #[track_caller]
        fn used(&self, st: &AppState, emails: &str) {
            assert_eq!((st.config.remote.emails.as_str(), self.on_disk().as_str()), (emails, emails));
            assert_eq!(st.remote.readers(), [emails]);
        }

        /// Both have the settings of the file, and one of them serves the phone with those if it is
        /// to be served. The other one looks at the port again and again.
        #[track_caller]
        fn agree(&mut self, st: &mut AppState, other: &mut AppState) {
            let saved = config::saved_remote(&self.roots).unwrap();
            let one_serves = |st: &AppState, other: &AppState| {
                usize::from(st.remote.listening().is_some()) + usize::from(other.remote.listening().is_some())
                    == usize::from(saved.enabled)
            };
            for tried in 0..100 {
                self.pause(st);
                self.pause(other);
                // A read that ended long ago was not looked at here, where nothing wakes a window.
                if one_serves(st, other) && st.config.remote == saved && other.config.remote == saved {
                    break;
                }
                // A port that was let go is free once its last thread has ended.
                std::thread::sleep(Duration::from_millis(tried));
            }
            assert!(one_serves(st, other), "{:?} {:?}", st.remote.error, other.remote.error);
            for st in [st, other] {
                assert_eq!((&st.config.remote, &st.saved_config().remote), (&saved, &saved));
                assert_eq!(st.remote.used(), saved.enabled.then_some(&saved));
            }
        }
    }

    /// Another window's change, as it is saved there.
    fn saves(st: &mut AppState, change: impl FnOnce(&mut Remote)) {
        change(&mut st.config.remote);
        st.save_config();
    }

    fn free_port() -> String {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port().to_string()
    }

    fn press(st: &mut AppState, key: KeyName, text: Option<&str>) {
        crate::dialogs::key(st, Instant::now(), &key, Default::default(), text);
    }

    fn typed(st: &mut AppState, text: &str) {
        for letter in text.chars() {
            press(st, KeyName::Char(letter), Some(letter.encode_utf8(&mut [0; 4])));
        }
    }

    fn typing_in(st: &AppState, id: u32) -> bool {
        matches!(&st.dialog, Some(Dialog::Settings(page)) if page.focused_text_id() == Some(id))
    }

    /// Opens Settings with the keyboard at the end of field `id`.
    fn at(st: &mut AppState, id: u32) {
        st.dialog = Some(crate::dialogs::settings_page(st, Some(NAME)));
        for _ in 0..20 {
            if typing_in(st, id) {
                return press(st, KeyName::End, None);
            }
            press(st, KeyName::Tab, None);
        }
        panic!("the field was not reached");
    }

    fn at_emails(st: &mut AppState) {
        at(st, EMAILS);
    }

    /// Opens Settings and types `text` in place of what field `id` holds.
    fn retype(st: &mut AppState, id: u32, text: &str) {
        at(st, id);
        type_over(st, id, text);
    }

    /// The same in the field `id` that has the keyboard.
    fn type_over(st: &mut AppState, id: u32, text: &str) {
        let all = mdshared_ui::keys::Mods { ctrl: true, ..Default::default() };
        crate::dialogs::key(st, Instant::now(), &KeyName::Char('a'), all, None);
        press(st, KeyName::Backspace, None);
        typed(st, text);
        assert_eq!(shown_in(st, id), text);
    }

    fn entered(st: &mut AppState, id: u32, text: &str) {
        retype(st, id, text);
        press(st, KeyName::Enter, None);
    }

    fn shown_in(st: &AppState, id: u32) -> String {
        match &st.dialog {
            Some(Dialog::Settings(page)) => match page.form.value(id) {
                Some(Value::Text(text)) => text,
                _ => panic!("no such field"),
            },
            _ => panic!("Settings is closed"),
        }
    }

    fn shown(st: &AppState) -> String {
        shown_in(st, EMAILS)
    }

    fn said(st: &mut AppState) -> String {
        format!("{:?}", st.info.take().expect("it is said")).replace("\\\"", "'")
    }

    /// The caption under row `id`.
    fn help_of(st: &AppState, id: u32) -> String {
        let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
        let row = page.form.rows().iter().find(|row| row.id() == Some(id));
        let Some(Row::Text { help, .. } | Row::Toggle { help, .. }) = row else { panic!("no such row") };
        help.clone()
    }

    fn help(st: &AppState) -> String {
        help_of(st, EMAILS)
    }

    /// The caption under Phone view.
    fn state(st: &AppState) -> String {
        help_of(st, ENABLED)
    }

    const SIZE: (f32, f32) = (1000.0, 700.0);

    /// Draws Settings, so that its controls have their places.
    fn draw(st: &mut AppState) {
        use mdshared_ui::gfx::{Gfx, Painter, Rect};

        let mut gfx = Gfx::new();
        let mut bitmap = mdshared_text::Bitmap::new(SIZE.0 as u32, SIZE.1 as u32);
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
        let window = Rect::new(0.0, 0.0, SIZE.0, SIZE.1);
        crate::dialogs::draw_with(st, &mut Default::default(), Instant::now(), &mut painter, window, 1.0);
    }

    /// The middle of row `id`'s control, or of Close.
    fn place(st: &mut AppState, id: Option<u32>) -> (f32, f32) {
        draw(st);
        let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
        let form = &page.form;
        let rect = id.map_or_else(
            || form.close_rect(),
            |id| form.control_rect(form.rows().iter().position(|row| row.id() == Some(id)).unwrap()),
        );
        (rect.cx(), rect.cy())
    }

    /// The mouse button as the window gets it.
    fn button(st: &mut AppState, (x, y): (f32, f32), down: bool) {
        use mdshared_ui::host::{Button, Event};

        let button = Button::Left;
        let event = if down { Event::Press { x, y, button, clicks: 1 } } else { Event::Release { x, y, button } };
        st.offscreen_mouse(SIZE, event);
    }

    fn click(st: &mut AppState, id: Option<u32>) {
        let at = place(st, id);
        button(st, at, true);
        draw(st);
        button(st, at, false);
    }

    /// Half of a port or a name is another one, and half of an address can be somebody else's.
    #[test]
    fn a_field_is_used_and_saved_only_once_it_is_entered() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let page = |name: &str| super::super::pages().iter().position(|(page, _)| *page == name).unwrap();
        let rail = |st: &mut AppState, name: &str| {
            draw(st);
            let Some(Dialog::Settings(settings)) = &st.dialog else { panic!("Settings is closed") };
            let rail = settings.category_rect(page(name));
            button(st, (rail.cx(), rail.cy()), true);
            button(st, (rail.cx(), rail.cy()), false);
        };
        let (first, second) = (free_port(), free_port());
        type Leave<'a> = &'a dyn Fn(&mut AppState);
        let ways: [(u32, &str, Leave); 7] = [
            (EMAILS, "me@example.com", &|st| press(st, KeyName::Enter, None)),
            (PORT, &first, &|st| press(st, KeyName::Tab, None)),
            (HOSTNAME, "other.example.test", &|st| click(st, Some(PORT))),
            (TEAM, "other.cloudflareaccess.com", &|st| rail(st, super::super::NATIVE_AGENT)),
            (AUD, "other-app", &|st| click(st, None)),
            (EMAILS, "me@example.com, you@example.com", &|st| {
                // The menu of a right click takes the keyboard to its field.
                let (x, y) = place(st, Some(PORT));
                assert!(st.field_menu(x, y, Instant::now()));
            }),
            (PORT, &second, &|st| press(st, KeyName::Enter, None)),
        ];
        for (id, text, leave) in ways {
            let before = config::saved_remote(&windows.roots).unwrap();
            retype(&mut st, id, text);
            windows.pause(&mut st);
            windows.pause(&mut other);
            assert_eq!(config::saved_remote(&windows.roots).unwrap(), before, "typed: {text}");
            assert_eq!((st.remote.used(), &other.config.remote), (Some(&before), &before), "typed: {text}");
            assert_eq!(help_of(&st, id), "Press Enter or leave the field to use it.");
            leave(&mut st);
            let mut after = before;
            *field(&mut after, id) = text.into();
            assert_eq!(config::saved_remote(&windows.roots).unwrap(), after, "entered: {text}");
            assert_eq!(st.remote.used(), Some(&after), "entered: {text}");
            assert!(st.info.is_none());
            windows.agree(&mut st, &mut other);
            assert!(st.remote.listening().is_some(), "still this window");
        }
        st.menu = None;
        at(&mut st, PORT);
        assert_eq!((shown_in(&st, PORT), help_of(&st, PORT)), (second, String::new()));
        assert!(help(&st).starts_with("Nobody else"));
    }

    #[test]
    fn what_cannot_be_right_is_refused_when_it_is_entered() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let before = st.config.remote.clone();
        for (id, text, why) in [
            (PORT, "", "a port from 1 to 65535"),
            (PORT, "70000", "a port from 1 to 65535"),
            (HOSTNAME, "https://switch.example.test", "without https"),
            (HOSTNAME, "127.0.0.1", "without https"),
            (HOSTNAME, "", "without https"),
            (HOSTNAME, "  ", "without https"),
            (TEAM, "", "cloudflareaccess.com"),
            (AUD, "", "AUD tag"),
            (TEAM, "example.test", "cloudflareaccess.com"),
            (AUD, "a tag", "AUD tag"),
            (EMAILS, "me@example.co, you", "email address"),
        ] {
            entered(&mut st, id, text);
            let said = said(&mut st);
            assert!(said.contains(why) && said.contains(&format!("You typed '{text}'.")), "{said}");
            assert_eq!(shown_in(&st, id), *field(&mut before.clone(), id));
            assert_eq!(st.remote.used(), Some(&before));
            assert_eq!(config::saved_remote(&windows.roots).unwrap(), before);
        }
        // Emptied, nobody may read, in both windows.
        entered(&mut st, EMAILS, "");
        assert!(st.info.is_none() && st.remote.listening().is_none());
        windows.pause(&mut other);
        assert!(other.config.remote.emails.is_empty() && other.remote.listening().is_none());
    }

    /// Every field but the port is empty then, and is left so on the way through.
    #[test]
    fn the_first_setup_goes_from_field_to_field() {
        let windows = Windows::new();
        let mut st = windows.open();
        let port = free_port();
        saves(&mut st, |remote| *remote = Remote::default());
        at(&mut st, PORT);
        for _ in 0..4 {
            press(&mut st, KeyName::Tab, None);
        }
        assert!(typing_in(&st, EMAILS) && st.info.is_none());
        at(&mut st, PORT);
        for (id, text) in [
            (PORT, port.as_str()),
            (HOSTNAME, "switch.example.test"),
            (TEAM, "team.cloudflareaccess.com"),
            (AUD, "switch-app"),
            (EMAILS, "me@example.test"),
        ] {
            assert!(typing_in(&st, id));
            type_over(&mut st, id, text);
            press(&mut st, KeyName::Tab, None);
        }
        assert!(st.info.is_none() && st.remote.used().is_none(), "off");
        click(&mut st, Some(ENABLED));
        assert_eq!((st.remote.listening(), st.remote.readers()), (Some(port.as_str()), vec!["me@example.test".into()]));
    }

    /// Typing in a field and then pressing a control used to rebuild the page under the button.
    #[test]
    fn a_control_pressed_after_typing_an_address_does_what_it_says() {
        let windows = Windows::new();
        let mut st = windows.open();
        at_emails(&mut st);
        typed(&mut st, "m");
        click(&mut st, Some(ENABLED));
        assert!(!st.config.remote.enabled && !config::saved_remote(&windows.roots).unwrap().enabled);
        assert_eq!(st.remote.used(), None, "nothing listens");
        assert_eq!(shown(&st), "me@example.com");
        click(&mut st, Some(ENABLED));
        windows.used(&st, "me@example.com");
        at_emails(&mut st);
        typed(&mut st, ".tr");
        click(&mut st, None);
        assert!(st.dialog.is_none(), "closed");
        windows.used(&st, "me@example.com.tr");
    }

    /// New rows drop a press, so those of a server fault or of another window wait for the button.
    #[test]
    fn what_changes_while_a_button_is_held_does_not_take_its_control_away() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        st.dialog = Some(crate::dialogs::settings_page(&mut st, Some(NAME)));
        // Moved off before it is let go: the page then shows what it was told meanwhile.
        let at = place(&mut st, Some(ENABLED));
        button(&mut st, at, true);
        st.remote.error = Some("Phone view stopped.".into());
        refresh(&mut st);
        assert!(!state(&st).contains("stopped"));
        draw(&mut st);
        button(&mut st, (at.0, SIZE.1 - 1.0), false);
        assert_eq!(state(&st), "Phone view stopped.");

        saves(&mut other, |remote| remote.emails = "other@example.test".into());
        let at = place(&mut st, Some(ENABLED));
        button(&mut st, at, true);
        windows.pause(&mut st);
        assert_eq!(st.config.remote.emails, "other@example.test");
        draw(&mut st);
        button(&mut st, at, false);
        assert!(!st.config.remote.enabled, "switched off");
        assert_eq!(shown(&st), "other@example.test");

        let at = place(&mut st, None);
        button(&mut st, at, true);
        saves(&mut other, |remote| remote.emails = "third@example.test".into());
        windows.now += Duration::from_secs(60);
        windows.pause(&mut st);
        draw(&mut st);
        button(&mut st, at, false);
        assert!(st.dialog.is_none(), "closed");
    }

    /// However Settings ends without the field being left, and whatever comes in its place.
    #[test]
    fn a_typed_address_ends_with_its_settings_window() {
        use crate::{tabs::NewTab, term::Term};

        let mut windows = Windows::new();
        let mut st = windows.open();
        let tab = NewTab { label: "work".into(), color: [0; 3], session: None, account: None };
        let mut term = Term::empty((8, 4));
        term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        st.tabs.open(tab, term);
        type Close = fn(&mut AppState);
        let ways: [(&str, Close); 5] = [
            ("the quit question", |st| assert!(!st.ask_quit())),
            ("Escape", |st| press(st, KeyName::Escape, None)),
            ("a click beside it", |st| {
                draw(st);
                button(st, (1.0, 1.0), true);
                button(st, (1.0, 1.0), false);
            }),
            ("another Settings window", |st| st.dialog = Some(crate::dialogs::settings_page(st, None))),
            ("quitting", |st| {
                st.land_saves();
                assert!(st.exit_saves().is_ok());
            }),
        ];
        for (way, close) in ways {
            at_emails(&mut st);
            assert_eq!(shown(&st), "me@example.co", "before {way}");
            typed(&mut st, "m");
            assert_eq!(shown(&st), "me@example.com", "before {way}");
            close(&mut st);
            // Opened again at once, and left.
            at_emails(&mut st);
            assert_eq!(shown(&st), "me@example.co", "after {way}");
            press(&mut st, KeyName::Tab, None);
            windows.pause(&mut st);
            windows.used(&st, "me@example.co");
        }
    }

    /// Peek takes the keyboard from the field for as long as it is held.
    #[test]
    fn peek_does_not_use_a_half_typed_address() {
        use super::super::peek::By;

        let mut windows = Windows::new();
        let mut st = windows.open();
        at_emails(&mut st);
        typed(&mut st, "m");
        let peek = |st: &mut AppState, by: Option<By>| {
            let Some(Dialog::Settings(page)) = &mut st.dialog else { panic!("Settings is closed") };
            page.peek.by = by;
        };
        peek(&mut st, Some(By::Mouse));
        windows.pause(&mut st);
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "me@example.co");
        peek(&mut st, None);
        windows.pause(&mut st);
        windows.used(&st, "me@example.co");
        assert_eq!(shown(&st), "me@example.com");
        typed(&mut st, ".tr");
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "me@example.com.tr");
    }

    #[test]
    fn a_typed_address_never_takes_the_place_of_another_windows() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        // Typed, and typed back: no edit, so the other window's is shown and stays.
        at_emails(&mut st);
        typed(&mut st, "m");
        press(&mut st, KeyName::Backspace, None);
        assert_eq!(shown(&st), "me@example.co");
        saves(&mut other, |remote| remote.emails = "other@example.test".into());
        windows.pause(&mut st);
        assert_eq!(shown(&st), "other@example.test");
        press(&mut st, KeyName::Tab, None);
        windows.pause(&mut st);
        windows.used(&st, "other@example.test");
        assert!(st.info.is_none());

        // An edit: the other window's stays, and both are named.
        at_emails(&mut st);
        typed(&mut st, ".tr");
        saves(&mut other, |remote| remote.emails = "third@example.test".into());
        windows.pause(&mut st);
        assert_eq!(shown(&st), "other@example.test.tr", "still being typed");
        press(&mut st, KeyName::Enter, None);
        assert_eq!(shown(&st), "third@example.test");
        let text = said(&mut st);
        assert!(text.contains("to 'third@example.test'") && text.contains("typed 'other@example.test.tr'"), "{text}");
        // Another field saved there does not touch what is typed here.
        retype(&mut st, HOSTNAME, "mine.example.test");
        saves(&mut other, |remote| remote.audience = "other-app".into());
        windows.pause(&mut st);
        press(&mut st, KeyName::Tab, None);
        assert!(st.info.is_none());
        assert_eq!(
            (st.config.remote.hostname.as_str(), st.config.remote.audience.as_str()),
            ("mine.example.test", "other-app")
        );
        windows.agree(&mut st, &mut other);
        windows.used(&st, "third@example.test");
    }

    /// Holds the thread that writes the settings, as a slow disk does, until it is dropped.
    struct SlowDisk(Option<std::sync::mpsc::Sender<()>>);

    impl SlowDisk {
        fn new() -> Self {
            let (go, wait) = std::sync::mpsc::channel::<()>();
            crate::save_queue::set_threaded(true);
            drop(crate::save_queue::submit(|| {}, move || wait.recv().is_ok()));
            Self(Some(go))
        }

        /// The saves that wait land, as they do when the window wakes.
        fn go(self, st: &mut AppState) {
            self.land();
            st.drain_config();
        }

        /// The same, and no window has looked yet.
        fn land(mut self) {
            self.0 = None;
            crate::save_queue::set_threaded(true);
            crate::save_queue::flush();
        }
    }

    impl Drop for SlowDisk {
        fn drop(&mut self) {
            crate::save_queue::set_threaded(false);
        }
    }

    #[test]
    fn a_change_counts_only_once_its_save_has_succeeded() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let before = st.config.remote.clone();
        at_emails(&mut st);
        typed(&mut st, "m");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        for _ in 0..2 {
            assert_eq!((windows.on_disk().as_str(), st.remote.used()), ("me@example.co", Some(&before)));
            assert_eq!(help(&st), "Saving. It counts once it is saved.");
            windows.pause(&mut st);
        }
        disk.go(&mut st);
        windows.used(&st, "me@example.com");
        assert!(st.info.is_none());

        // The switch too.
        let disk = SlowDisk::new();
        click(&mut st, Some(ENABLED));
        assert!(!st.config.remote.enabled && st.remote.listening().is_some());
        assert_eq!(state(&st), "Saving. It counts once it is saved.");
        disk.go(&mut st);
        assert_eq!(st.remote.listening(), None);
        click(&mut st, Some(ENABLED));
        assert!(st.remote.listening().is_some());

        // Another window saved another one meanwhile, which this one has not read yet.
        windows.pause(&mut other);
        at_emails(&mut st);
        typed(&mut st, ".tr");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.emails = "other@example.test".into());
        assert_eq!(st.remote.readers(), ["me@example.com"]);
        disk.go(&mut st);
        let text = said(&mut st);
        assert!(text.contains("is still 'other@example.test', you typed 'me@example.com.tr'"), "{text}");
        assert_eq!(shown(&st), "other@example.test");
        windows.used(&st, "other@example.test");
        windows.agree(&mut st, &mut other);
    }

    #[test]
    fn an_address_whose_save_ended_shows_at_once_whether_the_phone_view_runs() {
        let windows = Windows::new();
        let mut st = windows.open();
        entered(&mut st, EMAILS, "");
        let missing = state(&st);
        assert_eq!(st.remote.error.as_ref(), Some(&missing));

        typed(&mut st, "me@example.com");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        assert_eq!(state(&st), missing);
        // It ends while a button is held: the control under it stays until the release.
        let at = place(&mut st, Some(HOSTNAME));
        button(&mut st, at, true);
        disk.go(&mut st);
        windows.used(&st, "me@example.com");
        assert_eq!(state(&st), missing);
        button(&mut st, at, false);
        assert!(state(&st).starts_with("Read-only access"), "{}", state(&st));
        assert!(help(&st).starts_with("Nobody else"), "{}", help(&st));

        // And the other way round.
        entered(&mut st, EMAILS, "");
        assert_eq!((st.remote.listening(), state(&st)), (None, missing));
    }

    /// Off in one window ends it in both, whatever is under way in the other.
    #[track_caller]
    fn off_ends_both(windows: &mut Windows, st: &mut AppState, other: &mut AppState) {
        saves(other, |remote| remote.enabled = false);
        windows.pause(st);
        windows.pause(other);
        assert_eq!((st.remote.used(), other.remote.used()), (None, None));
        assert!(!st.config.remote.enabled && !st.saved_config().remote.enabled);
    }

    /// The refused save of an address, and a port entered while it waited: this window used to go on
    /// with the port that nobody saved, and never looked at the saved settings again.
    #[test]
    fn a_refused_save_and_a_later_change_leave_both_windows_on_the_saved_settings() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let before = st.config.remote.port.clone();
        let port = free_port();
        at_emails(&mut st);
        typed(&mut st, "m");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        entered(&mut st, PORT, &port);
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.emails = "other@example.test".into());
        disk.go(&mut st);
        let text = said(&mut st);
        for part in [
            format!("Local port is still '{before}', you typed '{port}'."),
            "Your email is still 'other@example.test', you typed 'me@example.com'.".into(),
        ] {
            assert!(text.contains(&part), "{text}");
        }
        assert_eq!((shown_in(&st, PORT), shown(&st)), (before.clone(), "other@example.test".into()));
        windows.agree(&mut st, &mut other);
        assert_eq!(st.remote.listening(), Some(before.as_str()), "in the window that served it");
        off_ends_both(&mut windows, &mut st, &mut other);

        // The same save without a conflict: the later change goes in after it.
        saves(&mut other, |remote| remote.enabled = true);
        windows.agree(&mut st, &mut other);
        at_emails(&mut st);
        typed(&mut st, ".tr");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        entered(&mut st, PORT, &port);
        disk.go(&mut st);
        assert!(st.info.is_none());
        windows.agree(&mut st, &mut other);
        assert_eq!((&st.config.remote.port, st.config.remote.emails.as_str()), (&port, "other@example.test.tr"));
    }

    /// What was typed on top of a refused value goes on from the one that stayed, but another
    /// window's is not overwritten without a word.
    #[test]
    fn typing_on_over_a_refused_value_keeps_what_another_window_saved() {
        for (id, [first, second, theirs]) in [
            (PORT, [free_port(), free_port(), free_port()]),
            (EMAILS, ["first@example.test", "second@example.test", "theirs@example.test"].map(String::from)),
        ] {
            let mut windows = Windows::new();
            let (mut st, mut other) = (windows.open(), windows.open());
            at(&mut st, id);
            let disk = SlowDisk::new();
            type_over(&mut st, id, &first);
            press(&mut st, KeyName::Enter, None);
            type_over(&mut st, id, &second);
            crate::save_queue::set_threaded(false);
            saves(&mut other, |remote| field(remote, id).clone_from(&theirs));
            disk.go(&mut st);
            assert!(said(&mut st).contains(&format!("is still '{theirs}', you typed '{first}'.")));
            assert_eq!(shown_in(&st, id), second, "still being typed");
            press(&mut st, KeyName::Enter, None);
            let text = said(&mut st);
            assert!(text.contains(&format!("to '{theirs}'")) && text.contains(&format!("typed '{second}'")), "{text}");
            assert_eq!(shown_in(&st, id), theirs);
            windows.agree(&mut st, &mut other);
            assert_eq!(*field(&mut st.config.remote, id), theirs);
        }
    }

    /// A save of something else waits: what is shown and what a click changes is what is saved.
    #[test]
    fn the_page_follows_the_other_window_while_another_save_waits() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        at(&mut st, HOSTNAME);
        let disk = SlowDisk::new();
        st.config.show_archived = !st.config.show_archived;
        let archived = st.config.show_archived;
        st.save_config();
        entered(&mut st, HOSTNAME, "mine.example.test");
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| {
            remote.enabled = false;
            remote.emails = "other@example.test".into();
        });
        read_until(&mut windows, &mut st, |st| st.remote.used().is_none());
        assert_eq!(shown(&st), "other@example.test");
        assert!(help(&st).starts_with("Nobody else") && state(&st).starts_with("Read-only"), "{}", state(&st));
        assert_eq!(
            (shown_in(&st, HOSTNAME).as_str(), help_of(&st, HOSTNAME).as_str()),
            ("mine.example.test", "Saving. It counts once it is saved.")
        );
        // Shown off, so a click turns it on.
        click(&mut st, Some(ENABLED));
        assert!(st.config.remote.enabled && state(&st).starts_with("Saving"));
        disk.go(&mut st);
        assert!(st.info.is_none(), "{:?}", st.info);
        windows.agree(&mut st, &mut other);
        assert_eq!(st.config.show_archived, archived);
        let remote = &st.config.remote;
        assert_eq!(
            (remote.enabled, remote.hostname.as_str(), remote.emails.as_str()),
            (true, "mine.example.test", "other@example.test")
        );

        // The same while the native agent's settings are read again.
        press(&mut st, KeyName::Escape, None);
        saves(&mut other, |remote| remote.audience = "other-app".into());
        let disk = SlowDisk::new();
        st.follow_native_settings();
        assert!(st.config_job.is_some());
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.enabled = false);
        read_until(&mut windows, &mut st, |st| st.remote.used().is_none());
        at(&mut st, HOSTNAME);
        click(&mut st, Some(ENABLED));
        disk.go(&mut st);
        windows.agree(&mut st, &mut other);
        assert!(st.config.remote.enabled && st.info.is_none(), "{:?}", st.info);
    }

    /// Until `done`: a read on a thread of its own ends when it does.
    #[track_caller]
    fn read_until(windows: &mut Windows, st: &mut AppState, done: impl Fn(&AppState) -> bool) {
        crate::save_queue::set_threaded(true);
        let until = Instant::now() + Duration::from_secs(10);
        while !done(st) {
            assert!(Instant::now() < until, "not read");
            windows.pause(st);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Something else is being saved, a change made here waits behind it, and another window's of the
    /// same field is read meanwhile: the change used to be compared with that one, and went over it.
    #[test]
    fn a_change_that_waits_does_not_go_over_another_windows() {
        for (id, mine, theirs) in
            [(PORT, free_port(), free_port()), (EMAILS, "mine@example.test".into(), "theirs@example.test".into())]
        {
            let mut windows = Windows::new();
            let (mut st, mut other) = (windows.open(), windows.open());
            let disk = SlowDisk::new();
            st.config.show_archived = !st.config.show_archived;
            let archived = st.config.show_archived;
            st.save_config();
            entered(&mut st, id, &mine);
            crate::save_queue::set_threaded(false);
            saves(&mut other, |remote| field(remote, id).clone_from(&theirs));
            let saved = other.config.remote.clone();
            read_until(&mut windows, &mut st, |st| st.remote.used() == Some(&saved));
            assert_eq!(shown_in(&st, id), mine, "still to be saved");
            disk.go(&mut st);
            let text = said(&mut st);
            assert!(text.contains(&format!("is still '{theirs}', you typed '{mine}'.")), "{text}");
            assert_eq!(shown_in(&st, id), theirs);
            windows.agree(&mut st, &mut other);
            assert_eq!((*field(&mut st.config.remote, id)).clone(), theirs);
            assert_eq!(st.config.show_archived, archived);
        }
    }

    /// On and off elsewhere counts here while a save waits, and the end of that save does not bring
    /// back what was read before the last of it.
    #[test]
    fn a_save_that_ends_does_not_turn_on_what_is_off_again() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        off_ends_both(&mut windows, &mut st, &mut other);
        let port = free_port();
        let disk = SlowDisk::new();
        entered(&mut st, PORT, &port);
        for on in [true, false, true] {
            crate::save_queue::set_threaded(false);
            saves(&mut other, |remote| remote.enabled = on);
            read_until(&mut windows, &mut st, |st| st.remote.used().is_some() == on);
            let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
            assert!(matches!(page.form.value(ENABLED), Some(Value::Bool(shown)) if shown == on));
            assert_eq!(shown_in(&st, PORT), port);
        }
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.enabled = false);
        crate::save_queue::set_threaded(true);
        disk.go(&mut st);
        assert_eq!(st.remote.used(), None);
        assert!(st.info.is_none());
        windows.agree(&mut st, &mut other);
        assert_eq!((st.config.remote.enabled, &st.config.remote.port), (false, &port));
    }

    /// Each save elsewhere has the native agent's settings read again here, which used to begin the
    /// 30 seconds anew.
    #[test]
    fn saves_of_something_else_do_not_put_off_the_look_at_the_phone_view() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        off_ends_both(&mut windows, &mut st, &mut other);
        st.configure_remote();
        let first = st.remote.deadline().unwrap();
        for n in 0..5 {
            std::thread::sleep(Duration::from_millis(5));
            other.config.show_archived = !other.config.show_archived;
            other.save_config();
            st.follow_native_settings();
            assert!(st.remote.deadline().unwrap() <= first, "{n}");
        }
        // One that cannot be read changes nothing and is tried again soon.
        let file = windows.roots.config_file();
        saves(&mut other, |remote| remote.enabled = true);
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"{").unwrap();
        st.remote_tick(first);
        assert!(st.remote.used().is_none() && !st.config.remote.enabled && !st.config_damaged);
        let again = st.remote.deadline().unwrap();
        assert!(again < Instant::now() + Duration::from_secs(4));
        std::fs::write(&file, good).unwrap();
        st.remote_tick(again);
        assert!(st.remote.used().is_some());
        windows.agree(&mut st, &mut other);
    }

    /// Half of a hostname in one window, and a save in the other: the half used to be saved, came in
    /// with that save, and the pause after typing there ended the wait for the rest of it.
    #[test]
    fn a_change_here_does_not_bring_in_what_is_half_typed_in_the_other_window() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        entered(&mut other, EMAILS, "other@example.test");
        retype(&mut other, HOSTNAME, "new.exam");
        press(&mut other, KeyName::Backspace, None);
        entered(&mut st, AUD, "switch-app-2");
        let hostname = |st: &AppState| st.remote.used().unwrap().hostname.clone();
        for _ in 0..3 {
            assert_eq!(
                (hostname(&st).as_str(), st.remote.readers()),
                ("switch.example.test", vec!["other@example.test".into()])
            );
            assert!(st.remote.listening().is_some());
            windows.pause(&mut other);
            windows.pause(&mut st);
        }
        typed(&mut other, "mple.test");
        press(&mut other, KeyName::Enter, None);
        assert!(st.info.is_none() && other.info.is_none());
        windows.agree(&mut st, &mut other);
        assert_eq!((hostname(&st).as_str(), st.config.remote.audience.as_str()), ("new.example.test", "switch-app-2"));
        assert!(st.remote.listening().is_some());
        off_ends_both(&mut windows, &mut st, &mut other);
    }

    #[test]
    fn off_in_the_other_window_ends_it_here_whatever_is_under_way() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        // Typed here and not entered.
        retype(&mut st, HOSTNAME, "half.exam");
        off_ends_both(&mut windows, &mut st, &mut other);
        assert_eq!(shown_in(&st, HOSTNAME), "half.exam");
        press(&mut st, KeyName::Escape, None);
        saves(&mut other, |remote| remote.enabled = true);
        windows.agree(&mut st, &mut other);

        // Entered here, and its save refused.
        let lock = no_saves(&windows);
        entered(&mut st, HOSTNAME, "mine.example.test");
        assert!(said(&mut st).contains("you typed 'mine.example.test'"));
        std::fs::remove_dir(&lock).unwrap();
        off_ends_both(&mut windows, &mut st, &mut other);
        saves(&mut other, |remote| remote.enabled = true);
        windows.agree(&mut st, &mut other);

        // Entered here, and its save waits behind a busy disk: the read does not.
        let disk = SlowDisk::new();
        entered(&mut st, HOSTNAME, "mine.example.test");
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.enabled = false);
        read_until(&mut windows, &mut st, |st| st.remote.used().is_none());
        assert_eq!(st.config.remote.hostname, "mine.example.test", "its save goes on");
        disk.go(&mut st);
        assert!(st.info.is_none());
        windows.agree(&mut st, &mut other);
        assert_eq!((st.config.remote.enabled, st.config.remote.hostname.as_str()), (false, "mine.example.test"));

        // The native agent's settings are read again here, which waits too.
        saves(&mut other, |remote| remote.enabled = true);
        windows.agree(&mut st, &mut other);
        press(&mut st, KeyName::Escape, None);
        let disk = SlowDisk::new();
        st.follow_native_settings();
        assert!(st.config_job.is_some());
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.enabled = false);
        windows.pause(&mut st);
        assert_eq!(st.remote.used(), None);
        disk.go(&mut st);
        assert_eq!((st.remote.used(), st.config.remote.enabled), (None, false));
    }

    /// No window can save until the folder this gives has gone.
    fn no_saves(windows: &Windows) -> std::path::PathBuf {
        let mut lock = windows.roots.config_file().into_os_string();
        lock.push(".lock");
        _ = std::fs::remove_file(&lock);
        std::fs::create_dir(&lock).unwrap();
        lock.into()
    }

    /// Changes, half typed ones, refusals, waiting saves and reads in two windows, in any order.
    #[test]
    fn two_windows_end_with_the_settings_of_the_file() {
        let given = |name: &str| std::env::var(name).ok().and_then(|n| n.parse().ok());
        (given("FROM").unwrap_or(1)..=given("SEEDS").unwrap_or(75)).for_each(two_windows);
    }

    /// A click on Phone view, whatever it shows.
    fn switch(st: &mut AppState) {
        let page = crate::dialogs::settings_page(st, Some(NAME));
        let Dialog::Settings(settings) = &page else { panic!("not Settings") };
        let Some(Value::Bool(on)) = settings.form.value(ENABLED) else { panic!("no switch") };
        st.dialog = Some(page);
        apply(st, ENABLED, Value::Bool(!on));
    }

    /// What the file held, one after the other. Looked at after each step where the settings are
    /// written, so none is left out.
    #[derive(Clone)]
    struct History(Roots, std::sync::Arc<std::sync::Mutex<Vec<Remote>>>);

    impl History {
        fn look(&self) {
            let Self(roots, seen) = self.clone();
            drop(crate::save_queue::submit(
                || {},
                move || {
                    let (now, mut seen) = (config::saved_remote(&roots).unwrap(), seen.lock().unwrap());
                    if seen.last() != Some(&now) {
                        seen.push(now);
                    }
                },
            ));
        }

        /// The server of `st` uses one of them, none older than the one `at` that it used before.
        #[track_caller]
        fn serves(&self, st: &AppState, at: &mut usize) {
            let (used, seen) = (st.remote.used(), self.1.lock().unwrap());
            let found = seen.iter().skip(*at).position(|saved| saved.enabled.then_some(saved) == used);
            *at += found.unwrap_or_else(|| panic!("{used:?} is older than {at} of {seen:?}"));
        }
    }

    /// One value that was entered. No two are the same.
    struct Entry {
        window: usize,
        id: u32,
        text: String,
        /// The values it may take the place of in the file: the one shown when it was typed, and those
        /// before it that were entered here too.
        over: Vec<String>,
    }

    fn two_windows(seed: u64) {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut dice = |sides: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % sides
        };
        let mut windows = Windows::new();
        let mut both = [windows.open(), windows.open()];
        let history = History(windows.roots.clone(), Default::default());
        history.look();
        let (mut ports, mut entries): (Vec<_>, Vec<Entry>) = ((0..12).map(|_| free_port()).collect(), Vec::new());
        ports.sort();
        ports.dedup();
        let mut at = [0; 2];
        // The disk is slow for one window, and the other one saves meanwhile.
        let (mut disk, mut slow, mut lock) = (None::<SlowDisk>, 0, None);
        for step in 0..40 {
            let window = dice(2) as usize;
            crate::save_queue::set_threaded(disk.is_some() && window == slow);
            let st = &mut both[window];
            // Often the same field in both windows.
            let id = match FIELDS[(seed + dice(2)) as usize % 5].0 {
                PORT if ports.is_empty() => AUD,
                id => id,
            };
            let value = |kind: &str| match id {
                HOSTNAME => format!("{kind}{step}.example.test"),
                TEAM => format!("{kind}{step}.cloudflareaccess.com"),
                AUD => format!("{kind}{step}"),
                _ => format!("{kind}{step}@example.test"),
            };
            match dice(17) {
                way @ 0..=3 => {
                    let text = if id == PORT { ports.pop().unwrap() } else { value("whole") };
                    self::at(st, id);
                    let from = shown_in(st, id);
                    type_over(st, id, &text);
                    let mut over = vec![from.clone()];
                    if let Some(own) = entries.iter().find(|entry| entry.window == window && entry.text == from) {
                        over.extend_from_slice(&own.over);
                    }
                    entries.push(Entry { window, id, text, over });
                    press(st, if way == 3 { KeyName::Tab } else { KeyName::Enter }, None);
                }
                // Typed, and dropped with this window at the latest when it opens Settings again.
                4 if id != PORT => retype(st, id, &value("half")),
                4 | 5 => switch(st),
                6 => match lock.take() {
                    Some(lock) => std::fs::remove_dir(lock).unwrap(),
                    None if disk.is_none() => lock = Some(no_saves(&windows)),
                    None => {}
                },
                7 if disk.is_none() => (disk, slow) = (Some(SlowDisk::new()), window),
                7 => {
                    // The saves that wait land, and the windows see it one after the other.
                    disk.take().unwrap().land();
                    for (st, at) in both.iter_mut().zip(&mut at) {
                        if dice(2) == 0 {
                            st.drain_config();
                            history.look();
                            history.serves(st, at);
                        }
                    }
                }
                8 => {
                    st.config.show_archived = !st.config.show_archived;
                    st.save_config();
                }
                9 => st.follow_native_settings(),
                // Switched in the other window while this one's save waits, and perhaps read here.
                10..=12 if disk.is_some() => {
                    crate::save_queue::set_threaded(false);
                    switch(&mut both[1 - slow]);
                    history.look();
                    crate::save_queue::set_threaded(true);
                    windows.now += Duration::from_secs(10);
                    for _ in 0..3 * dice(2) {
                        both[slow].remote_tick(windows.now);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                _ => {
                    windows.now += Duration::from_secs(10);
                    st.remote_tick(windows.now);
                    if dice(2) == 0 {
                        // A read on a thread of its own has mostly ended by then.
                        std::thread::sleep(Duration::from_millis(1));
                        st.remote_tick(windows.now);
                    }
                }
            }
            history.look();
            println!("seed {seed}, step {step}");
            for (n, st) in both.iter().enumerate() {
                let half = format!("{:?} {:?}", st.remote.used(), st.saved_config().remote);
                assert!(!half.contains("half"), "{half}");
                history.serves(st, &mut at[n]);
            }
        }
        if let Some(disk) = disk {
            disk.land();
        }
        if let Some(lock) = lock {
            std::fs::remove_dir(lock).unwrap();
        }
        for (n, st) in both.iter_mut().enumerate() {
            st.drain_config();
            history.look();
            history.serves(st, &mut at[n]);
            press(st, KeyName::Escape, None);
        }
        let saved = history.1.lock().unwrap().clone();
        for Entry { id, text, over, .. } in &entries {
            let mut values = saved.iter().map(|saved| field(&mut saved.clone(), *id).clone()).collect::<Vec<_>>();
            values.dedup();
            if let Some(found) = values.iter().position(|value| value == text) {
                assert!(over.contains(&values[found - 1]), "{text} went over {values:?}");
            }
        }
        let [st, other] = &mut both;
        windows.agree(st, other);
        saves(st, |remote| remote.enabled = true);
        windows.agree(st, other);
        off_ends_both(&mut windows, st, other);
        println!("seed {seed}");
    }

    /// The disk takes nothing: who could read still can, and nobody else.
    #[test]
    fn a_refused_save_leaves_the_saved_settings_in_use_and_says_what_was_entered() {
        let windows = Windows::new();
        let mut st = windows.open();
        at_emails(&mut st);
        typed(&mut st, "m");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        // Typed on while that save waits.
        typed(&mut st, "x");
        let lock = no_saves(&windows);
        disk.go(&mut st);
        windows.used(&st, "me@example.co");
        let text = said(&mut st);
        assert!(text.contains("Your email is still 'me@example.co', you typed 'me@example.com'."), "{text}");
        assert_eq!(shown(&st), "me@example.comx");
        // What was typed since goes on from the address that stayed.
        press(&mut st, KeyName::Backspace, None);
        std::fs::remove_dir(&lock).unwrap();
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "me@example.com");
        assert!(st.info.is_none());

        // The switch goes back.
        let lock = no_saves(&windows);
        click(&mut st, Some(ENABLED));
        assert!(said(&mut st).contains("Phone view is still on."));
        assert!(st.config.remote.enabled && st.remote.listening().is_some());
        let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
        assert!(matches!(page.form.value(ENABLED), Some(Value::Bool(true))));
        std::fs::remove_dir(&lock).unwrap();
    }

    #[test]
    fn a_refused_change_keeps_a_closing_window_open_once() {
        use crate::app::ExitStop;

        // Found by the exit itself, or by the window just before it.
        let found: [fn(&mut AppState); 2] = [AppState::land_saves, AppState::drain_config];
        for find in found {
            let windows = Windows::new();
            let (mut st, mut other) = (windows.open(), windows.open());
            at_emails(&mut st);
            typed(&mut st, "m");
            let mut disk = SlowDisk::new();
            press(&mut st, KeyName::Enter, None);
            crate::save_queue::set_threaded(false);
            saves(&mut other, |remote| remote.emails = "other@example.test".into());
            st.dialog = None;
            st.quit = true;
            disk.0 = None;
            find(&mut st);
            st.land_saves();
            let Err(ExitStop::Remote(why)) = st.exit_saves() else { panic!("the window closed") };
            assert!(why.contains("is still \"other@example.test\", you typed \"me@example.com\"."), "{why}");
            assert!(st.exit_saves().is_ok(), "closed again");
        }

        // One that was said while the window was open does not stop it.
        let windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        at_emails(&mut st);
        typed(&mut st, "m");
        let disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        crate::save_queue::set_threaded(false);
        saves(&mut other, |remote| remote.emails = "last@example.test".into());
        disk.go(&mut st);
        assert!(st.info.is_some());
        st.quit = true;
        st.land_saves();
        assert!(st.exit_saves().is_ok());
    }
}
