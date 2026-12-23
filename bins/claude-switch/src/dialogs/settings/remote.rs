use mdshared_ui::settings::{Row, Value};

use super::Settings;
use crate::dialogs::Dialog;
use crate::state::AppState;

pub(super) const NAME: &str = "Remote";
pub(super) const ENABLED: u32 = 16000;
pub(super) const PORT: u32 = 16001;
pub(super) const HOSTNAME: u32 = 16002;
pub(super) const TEAM: u32 = 16003;
pub(super) const AUD: u32 = 16004;
pub(super) const EMAILS: u32 = 16005;

pub(super) fn owns(id: u32) -> bool {
    (ENABLED..=EMAILS).contains(&id)
}

/// The addresses as they stand in their field. Half of one can be somebody else's, so they are
/// neither used nor saved before Enter ([`use_typed_emails`]).
pub(super) struct Typed {
    text: String,
    /// The ones in use when the typing began: another window can save others meanwhile.
    from: String,
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    rows_with(st, None)
}

fn rows_with(st: &AppState, typed: Option<&Typed>) -> Vec<Row> {
    let settings = &st.config.remote;
    vec![
        Row::toggle(ENABLED, "Phone view", settings.enabled)
            .help(st.remote.error.as_deref().unwrap_or("Read-only access to native tabs through Cloudflare Access.")),
        Row::text(PORT, "Local port", settings.port.clone()),
        Row::text(HOSTNAME, "Hostname", settings.hostname.clone()),
        Row::text(TEAM, "Team domain", settings.team_domain.clone()),
        Row::text(AUD, "App AUD", settings.audience.clone()),
        Row::text(EMAILS, "Your email", typed.map_or(&settings.emails, |typed| &typed.text)).help(if typed.is_some() {
            "Press Enter to use it."
        } else if st.remote.saving.is_some() {
            "Saving. It is used once it is saved."
        } else {
            "Nobody else can read. Separate with commas."
        }),
    ]
}

pub(super) fn apply(st: &mut AppState, id: u32, value: Value) {
    if st.config_damaged || st.source.is_demo() {
        return;
    }
    let settings = &mut st.config.remote;
    match (id, value) {
        (EMAILS, Value::Text(text)) => {
            // `me@example.co` on the way to `me@example.com` is someone else: neither used nor
            // saved, where another window would find it. Typed back to what it was, it is no edit.
            if let Some(Dialog::Settings(page)) = &mut st.dialog {
                let from = page.emails.take().map_or_else(|| settings.emails.clone(), |typed| typed.from);
                page.emails = (text != from).then_some(Typed { text, from });
            }
            return refresh(st);
        }
        (ENABLED, Value::Bool(enabled)) => settings.enabled = enabled,
        (PORT, Value::Text(port)) => settings.port = port,
        (HOSTNAME, Value::Text(host)) => settings.hostname = host,
        (TEAM, Value::Text(team)) => settings.team_domain = team,
        (AUD, Value::Text(audience)) => settings.audience = audience,
        _ => return,
    }
    if id == ENABLED {
        st.configure_remote();
    } else {
        st.remote_typed(std::time::Instant::now());
    }
    st.save_config();
    refresh(st);
}

/// Whether Your email has the keyboard.
pub(crate) fn typing(page: &Settings) -> bool {
    page.focused_text_id() == Some(EMAILS)
}

/// Enter in Your email: saves the typed addresses, which then may read. Those another window saved
/// meanwhile stay, and what was typed is said.
pub(crate) fn use_typed_emails(st: &mut AppState) {
    let Some(Dialog::Settings(page)) = &mut st.dialog else { return };
    let Some(typed) = page.emails.take() else { return };
    let used = &st.config.remote.emails;
    if !st.config_damaged && *used != typed.text {
        if *used == typed.from {
            st.save_remote_emails(typed.text);
        } else {
            let used = if used.is_empty() { "nothing" } else { used };
            let text = format!(
                "Another window changed it to {used} while you were typing. That one is used. You typed: {}",
                typed.text
            );
            st.error("Your email was not changed", text);
        }
    }
    refresh(st);
}

/// The addresses `emails` could not be saved, and `used` stay: what is typed by now goes on from
/// those.
pub(crate) fn refused(st: &mut AppState, emails: &str, used: &str) {
    if let Some(Dialog::Settings(page)) = &mut st.dialog
        && let Some(typed) = page.emails.as_mut().filter(|typed| typed.from == emails)
    {
        used.clone_into(&mut typed.from);
    }
    refresh(st);
}

/// Shows the settings, and why nothing listens, as they are now, or once the button is up
/// ([`catch_up`]).
pub(crate) fn refresh(st: &mut AppState) {
    let rows = match &st.dialog {
        Some(Dialog::Settings(settings)) => rows_with(st, settings.emails.as_ref()),
        _ => return,
    };
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == NAME
    {
        settings.remote_stale = settings.held();
        if !settings.remote_stale {
            settings.form.set_rows(rows);
        }
    }
}

/// [`refresh`] that waited for the button.
pub(super) fn catch_up(st: &mut AppState) {
    if matches!(&st.dialog, Some(Dialog::Settings(page)) if page.remote_stale) {
        refresh(st);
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

    #[test]
    fn a_typed_change_is_used_after_a_pause_and_switching_off_at_once() {
        let scratch = crate::testing::Scratch::new("cs-remote-typed");
        let folder = scratch.to_path_buf();
        let roots = Roots { home: folder.clone(), appdata: folder };
        config::save(&roots, &config::load(&roots)).unwrap();
        let mut st = AppState::new(Source::Real(roots), None, Default::default());
        let free = || {
            let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            probe.local_addr().unwrap().port().to_string()
        };
        let (first, second) = (free(), free());
        let text = |value: &str| Value::Text(value.into());
        for (id, value) in [
            (PORT, first.as_str()),
            (HOSTNAME, "switch.example.test"),
            (TEAM, "team.cloudflareaccess.com"),
            (AUD, "switch-app"),
        ] {
            apply(&mut st, id, text(value));
        }
        st.save_remote_emails("me@example.test".into());
        assert_eq!((st.remote.listening(), st.remote.deadline()), (None, None), "off, so nothing waits");
        apply(&mut st, ENABLED, Value::Bool(true));
        assert_eq!(st.remote.listening(), Some(first.as_str()));

        for typed in 1..=second.len() {
            apply(&mut st, PORT, text(&second[..typed]));
            st.remote_tick(Instant::now());
            assert_eq!(st.remote.listening(), Some(first.as_str()), "still being typed: {}", &second[..typed]);
        }
        assert_eq!(st.config.remote.port, second);
        assert!(st.remote.deadline().is_some());
        st.remote_tick(Instant::now() + Duration::from_secs(1));
        assert_eq!(st.remote.listening(), Some(second.as_str()));

        apply(&mut st, HOSTNAME, text("other.example.test"));
        apply(&mut st, ENABLED, Value::Bool(false));
        assert_eq!(st.remote.listening(), None);
        assert!(st.remote.deadline().unwrap() > Instant::now() + Duration::from_secs(10), "the typed text is dropped");
    }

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
    }

    fn press(st: &mut AppState, key: KeyName, text: Option<&str>) {
        crate::dialogs::key(st, Instant::now(), &key, Default::default(), text);
    }

    fn typed(st: &mut AppState, text: &str) {
        for letter in text.chars() {
            press(st, KeyName::Char(letter), Some(letter.encode_utf8(&mut [0; 4])));
        }
    }

    /// Opens Settings with the keyboard at the end of Your email.
    fn at_emails(st: &mut AppState) {
        st.dialog = Some(crate::dialogs::settings_page(st, Some(NAME)));
        for _ in 0..20 {
            if matches!(&st.dialog, Some(Dialog::Settings(page)) if page.focused_text_id() == Some(EMAILS)) {
                return press(st, KeyName::End, None);
            }
            press(st, KeyName::Tab, None);
        }
        panic!("the field was not reached");
    }

    fn shown(st: &AppState) -> String {
        match &st.dialog {
            Some(Dialog::Settings(page)) => match page.form.value(EMAILS) {
                Some(Value::Text(text)) => text,
                _ => panic!("no such field"),
            },
            _ => panic!("Settings is closed"),
        }
    }

    /// The caption under Your email.
    fn help(st: &AppState) -> String {
        let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
        let row = page.form.rows().iter().find(|row| row.id() == Some(EMAILS));
        let Some(Row::Text { help, .. }) = row else { panic!("no such field") };
        help.clone()
    }

    /// The caption under Phone view.
    fn state(st: &AppState) -> String {
        let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
        let row = page.form.rows().iter().find(|row| row.id() == Some(ENABLED));
        let Some(Row::Toggle { help, .. }) = row else { panic!("no such switch") };
        help.clone()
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

    /// Half of an address can be somebody else's.
    #[test]
    fn only_enter_in_its_field_uses_a_typed_address() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        at_emails(&mut st);
        typed(&mut st, "m");
        let mut waits = |st: &mut AppState, how: &str| {
            windows.pause(st);
            windows.pause(&mut other);
            windows.used(st, "me@example.co");
            assert_eq!(other.config.remote.emails, "me@example.co", "{how}");
            assert_eq!((shown(st).as_str(), help(st).as_str()), ("me@example.com", "Press Enter to use it."), "{how}");
        };
        waits(&mut st, "a pause");
        press(&mut st, KeyName::Tab, None);
        waits(&mut st, "Tab");
        click(&mut st, Some(PORT));
        waits(&mut st, "a click in another field");
        press(&mut st, KeyName::Enter, None);
        waits(&mut st, "Enter in another field");
        let native = super::super::pages().iter().position(|(name, _)| *name == super::super::NATIVE_AGENT).unwrap();
        let own = super::super::pages().iter().position(|(name, _)| *name == NAME).unwrap();
        for page in [native, own] {
            draw(&mut st);
            let Some(Dialog::Settings(settings)) = &st.dialog else { panic!("Settings is closed") };
            let rail = settings.category_rect(page);
            button(&mut st, (rail.cx(), rail.cy()), true);
            button(&mut st, (rail.cx(), rail.cy()), false);
        }
        waits(&mut st, "another page");
        click(&mut st, Some(EMAILS));
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "me@example.com");
        assert_eq!((shown(&st).as_str(), help(&st).starts_with("Nobody else")), ("me@example.com", true));
        windows.pause(&mut other);
        assert_eq!(other.config.remote.emails, "me@example.com");
    }

    /// Typing in Your email and then pressing a control used to rebuild the page under the button.
    #[test]
    fn a_control_pressed_after_typing_an_address_does_what_it_says() {
        let mut windows = Windows::new();
        let mut st = windows.open();
        at_emails(&mut st);
        typed(&mut st, "m");
        click(&mut st, Some(ENABLED));
        assert!(!st.config.remote.enabled && !config::saved_remote(&windows.roots).unwrap().enabled);
        assert!(st.remote.readers().is_empty(), "nothing listens");
        assert_eq!(shown(&st), "me@example.com");
        click(&mut st, Some(ENABLED));
        windows.used(&st, "me@example.co");
        click(&mut st, None);
        assert!(st.dialog.is_none(), "closed");
        windows.pause(&mut st);
        windows.used(&st, "me@example.co");
    }

    /// New rows drop a press, so those of a server fault or of another window wait for the button.
    #[test]
    fn what_changes_while_a_button_is_held_does_not_take_its_control_away() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let toggle_help = |st: &AppState| {
            let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings is closed") };
            let Row::Toggle { help, .. } = &page.form.rows()[0] else { panic!("no such switch") };
            help.clone()
        };
        st.dialog = Some(crate::dialogs::settings_page(&mut st, Some(NAME)));
        // Moved off before it is let go: the page then shows what it was told meanwhile.
        let at = place(&mut st, Some(ENABLED));
        button(&mut st, at, true);
        st.remote.error = Some("Phone view stopped.".into());
        refresh(&mut st);
        assert!(!toggle_help(&st).contains("stopped"));
        draw(&mut st);
        button(&mut st, (at.0, SIZE.1 - 1.0), false);
        assert_eq!(toggle_help(&st), "Phone view stopped.");

        other.save_remote_emails("other@example.test".into());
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
        other.save_remote_emails("third@example.test".into());
        windows.now += Duration::from_secs(60);
        windows.pause(&mut st);
        draw(&mut st);
        button(&mut st, at, false);
        assert!(st.dialog.is_none(), "closed");
    }

    /// However Settings ends, and whatever comes in its place.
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
        let ways: [(&str, Close); 6] = [
            ("the quit question", |st| assert!(!st.ask_quit())),
            ("Escape", |st| press(st, KeyName::Escape, None)),
            ("Close", |st| click(st, None)),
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
        other.save_remote_emails("other@example.test".into());
        windows.pause(&mut st);
        assert_eq!(shown(&st), "other@example.test");
        press(&mut st, KeyName::Enter, None);
        windows.pause(&mut st);
        windows.used(&st, "other@example.test");
        assert!(st.info.is_none());

        // An edit: the other window's stays, and both are named.
        at_emails(&mut st);
        typed(&mut st, ".tr");
        other.save_remote_emails("third@example.test".into());
        windows.pause(&mut st);
        assert_eq!(shown(&st), "other@example.test.tr", "still being typed");
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "third@example.test");
        assert_eq!(shown(&st), "third@example.test");
        let said = format!("{:?}", st.info.take().expect("it is said"));
        assert!(said.contains("third@example.test") && said.contains("other@example.test.tr"), "{said}");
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
        fn go(&mut self, st: &mut AppState) {
            self.0 = None;
            st.drain_config();
            crate::save_queue::set_threaded(false);
        }
    }

    impl Drop for SlowDisk {
        fn drop(&mut self) {
            crate::save_queue::set_threaded(false);
        }
    }

    #[test]
    fn an_address_reads_only_once_its_save_has_succeeded() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        at_emails(&mut st);
        typed(&mut st, "m");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        // Nor when another setting starts the server again meanwhile.
        for _ in 0..2 {
            assert_eq!(
                (windows.on_disk().as_str(), st.remote.readers()),
                ("me@example.co", vec!["me@example.co".into()])
            );
            apply(&mut st, HOSTNAME, Value::Text("new.example.test".into()));
            st.remote_tick(windows.now + Duration::from_secs(5));
        }
        disk.go(&mut st);
        windows.used(&st, "me@example.com");
        assert!(st.info.is_none());

        // Another window saved another one meanwhile, which this one has not read yet.
        windows.pause(&mut other);
        typed(&mut st, ".tr");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        crate::save_queue::set_threaded(false);
        other.save_remote_emails("other@example.test".into());
        assert_eq!(windows.on_disk(), "other@example.test");
        assert_eq!(st.remote.readers(), ["me@example.com"]);
        disk.go(&mut st);
        assert_eq!(windows.on_disk(), "other@example.test");
        let said = format!("{:?}", st.info.take().expect("it is said"));
        assert!(said.contains("other@example.test") && said.contains("me@example.com.tr"), "{said}");
        assert_eq!(shown(&st), "other@example.test");
        assert_eq!(st.remote.readers(), ["other@example.test"], "the one that was removed is out");
        windows.pause(&mut st);
        windows.used(&st, "other@example.test");
    }

    #[test]
    fn an_address_whose_save_ended_shows_at_once_whether_the_phone_view_runs() {
        let windows = Windows::new();
        let mut st = windows.open();
        st.save_remote_emails(String::new());
        at_emails(&mut st);
        let missing = state(&st);
        assert_eq!(st.remote.error.as_ref(), Some(&missing));

        typed(&mut st, "me@example.com");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        assert_eq!((state(&st), help(&st).split('.').next()), (missing.clone(), Some("Saving")));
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
        at_emails(&mut st);
        typed(&mut st, ",me");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        disk.go(&mut st);
        assert_eq!(st.remote.listening(), None);
        assert_eq!(st.remote.error.as_ref(), Some(&state(&st)));
    }

    /// The refusal brings in what the other window saved, under an edit made here since.
    #[test]
    fn a_refused_address_and_a_later_edit_leave_the_phone_view_running() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let before = st.remote.listening().unwrap().to_owned();
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port().to_string();
        at_emails(&mut st);
        typed(&mut st, "m");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        apply(&mut st, PORT, Value::Text(free.clone()));
        crate::save_queue::set_threaded(false);
        other.save_remote_emails("other@example.test".into());
        disk.go(&mut st);
        assert!(st.info.is_some());
        windows.used(&st, "other@example.test");
        assert_eq!(st.remote.listening(), Some(before.as_str()), "the port may still be typed");
        drop(other);
        windows.pause(&mut st);
        windows.used(&st, "other@example.test");
        assert_eq!(st.remote.listening(), Some(free.as_str()));
    }

    #[test]
    fn a_refused_address_keeps_a_closing_window_open_once() {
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
            other.save_remote_emails("other@example.test".into());
            st.dialog = None;
            st.quit = true;
            disk.0 = None;
            find(&mut st);
            st.land_saves();
            let Err(ExitStop::Email(why)) = st.exit_saves() else { panic!("the window closed") };
            assert!(why.contains("other@example.test is still in use. You typed: me@example.com"), "{why}");
            assert!(st.exit_saves().is_ok(), "closed again");
        }

        // One that was said while the window was open does not stop it.
        let windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        at_emails(&mut st);
        typed(&mut st, "m");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        crate::save_queue::set_threaded(false);
        other.save_remote_emails("last@example.test".into());
        disk.go(&mut st);
        assert!(st.info.is_some());
        st.quit = true;
        st.land_saves();
        assert!(st.exit_saves().is_ok());
    }

    /// The disk takes nothing: who could read still can, and nobody else.
    #[test]
    fn a_refused_save_leaves_the_saved_address_in_use_and_says_what_was_typed() {
        let windows = Windows::new();
        let mut st = windows.open();
        at_emails(&mut st);
        typed(&mut st, "m");
        let mut disk = SlowDisk::new();
        press(&mut st, KeyName::Enter, None);
        // Typed on while that save waits.
        typed(&mut st, "x");
        let mut lock = windows.roots.config_file().into_os_string();
        lock.push(".lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        disk.go(&mut st);
        windows.used(&st, "me@example.co");
        let said = format!("{:?}", st.info.take().expect("it is said"));
        assert!(said.contains("me@example.co is still in use. You typed: me@example.com\""), "{said}");
        assert_eq!((shown(&st).as_str(), help(&st).as_str()), ("me@example.comx", "Press Enter to use it."));
        // What was typed since goes on from the address that stayed.
        std::fs::remove_dir(&lock).unwrap();
        press(&mut st, KeyName::Backspace, None);
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "me@example.com");
        assert!(st.info.is_none());
    }
}
