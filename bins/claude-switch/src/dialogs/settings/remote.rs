use mdshared_ui::settings::{Row, Value};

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

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let settings = &st.config.remote;
    let typed = st.remote.typed_emails();
    vec![
        Row::toggle(ENABLED, "Phone view", settings.enabled)
            .help(st.remote.error.as_deref().unwrap_or("Read-only access to native tabs through Cloudflare Access.")),
        Row::text(PORT, "Local port", settings.port.clone()),
        Row::text(HOSTNAME, "Hostname", settings.hostname.clone()),
        Row::text(TEAM, "Team domain", settings.team_domain.clone()),
        Row::text(AUD, "App AUD", settings.audience.clone()),
        Row::text(EMAILS, "Your email", typed.unwrap_or(&settings.emails)).help(if typed.is_some() {
            "Press Enter to use it."
        } else {
            "Nobody else can read. Separate with commas."
        }),
    ]
}

pub(super) fn apply(st: &mut AppState, id: u32, value: Value) {
    if st.config_damaged || st.source.is_demo() {
        return;
    }
    if id == EMAILS {
        if let Value::Text(emails) = value {
            // `me@example.co` on the way to `me@example.com` is someone else: neither used nor
            // saved, where another window would find it, before the field is left.
            st.remote.type_emails(emails, &st.config.remote.emails, std::time::Instant::now());
            refresh(st);
            left(st);
        }
        return;
    }
    // Another field: the addresses were left.
    use_typed_emails(st);
    let settings = &mut st.config.remote;
    match (id, value) {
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

/// Uses the typed addresses once their field does not have the keyboard any more: after Tab, a
/// press on another row, another page, or Settings closed by its button.
pub(super) fn left(st: &mut AppState) {
    if !matches!(&st.dialog, Some(Dialog::Settings(page)) if page.edits(EMAILS)) {
        use_typed_emails(st);
    }
}

/// As [`left`], from time to time. Something else can take the place of Settings while an address
/// is being typed, such as the question whether to quit: nobody said then that it is whole.
pub(crate) fn check_typed(st: &mut AppState) {
    if matches!(&st.dialog, Some(Dialog::Settings(_))) {
        left(st);
    } else {
        st.remote.take_typed_emails();
    }
}

/// Saves the typed addresses, if there are any, and lets them read from now on. Enter does. Those
/// another window saved meanwhile stay, and what was typed is said.
pub(crate) fn use_typed_emails(st: &mut AppState) {
    let Some(typed) = st.remote.take_typed_emails() else { return };
    let used = &st.config.remote.emails;
    if !st.config_damaged && *used != typed.text {
        if *used == typed.from {
            st.config.remote.emails.clone_from(&typed.text);
            st.save_config();
            // Not if another window's change turned out to be saved already.
            if st.config.remote.enabled && st.config.remote.emails == typed.text {
                st.configure_remote();
            }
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

/// Shows the settings, and why nothing listens, as they are now.
pub(crate) fn refresh(st: &mut AppState) {
    let rows = rows(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == NAME
    {
        settings.form.set_rows(rows);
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
            (EMAILS, "me@example.test"),
        ] {
            apply(&mut st, id, text(value));
        }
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

    /// Half of an address can be somebody else's.
    #[test]
    fn a_typed_address_reads_nothing_before_enter_or_the_next_field() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        at_emails(&mut st);
        typed(&mut st, "m");
        windows.pause(&mut st);
        windows.pause(&mut other);
        assert_eq!(shown(&st), "me@example.com", "what was typed stays in the field");
        windows.used(&st, "me@example.co");
        assert_eq!(other.config.remote.emails, "me@example.co");
        press(&mut st, KeyName::Enter, None);
        windows.used(&st, "me@example.com");
        assert_eq!(shown(&st), "me@example.com");
        windows.pause(&mut other);
        assert_eq!(other.config.remote.emails, "me@example.com");

        typed(&mut st, ".x");
        press(&mut st, KeyName::Tab, None);
        windows.used(&st, "me@example.com.x");
        // Settings closed by its button.
        at_emails(&mut st);
        typed(&mut st, "y");
        super::super::close_settings(&mut st);
        assert!(st.dialog.is_none());
        windows.used(&st, "me@example.com.xy");
    }

    #[test]
    fn escape_and_quitting_drop_a_half_typed_address() {
        let mut windows = Windows::new();
        let mut st = windows.open();
        let dropped = |st: &mut AppState, windows: &mut Windows| {
            assert_eq!(st.remote.typed_emails(), None);
            windows.pause(st);
            windows.used(st, "me@example.co");
            at_emails(st);
            assert_eq!(shown(st), "me@example.co");
        };
        at_emails(&mut st);
        typed(&mut st, "m");
        press(&mut st, KeyName::Escape, None);
        assert!(st.dialog.is_none());
        dropped(&mut st, &mut windows);

        // A press beside Settings.
        typed(&mut st, "m");
        st.settings_press(-1.0, -1.0, Default::default(), 1, Instant::now(), 1.0);
        assert!(st.dialog.is_none());
        dropped(&mut st, &mut windows);

        // Something else in the place of Settings.
        typed(&mut st, "m");
        st.dialog = None;
        assert!(st.remote.deadline().unwrap() <= Instant::now() + Duration::from_secs(1));
        windows.pause(&mut st);
        dropped(&mut st, &mut windows);

        typed(&mut st, "m");
        st.land_saves();
        assert!(st.exit_saves().is_ok());
        windows.used(&st, "me@example.co");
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
    fn a_pending_address_never_takes_the_place_of_another_windows() {
        let mut windows = Windows::new();
        let (mut st, mut other) = (windows.open(), windows.open());
        let mut save = |emails: &str| {
            other.config.remote.emails = emails.into();
            other.save_config();
        };
        // Typed, and typed back: no edit, so the other window's is shown and stays.
        at_emails(&mut st);
        typed(&mut st, "m");
        press(&mut st, KeyName::Backspace, None);
        assert_eq!(shown(&st), "me@example.co");
        save("other@example.test");
        windows.pause(&mut st);
        assert_eq!(shown(&st), "other@example.test");
        super::super::close_settings(&mut st);
        windows.pause(&mut st);
        windows.used(&st, "other@example.test");
        assert!(st.info.is_none());

        // An edit: the other window's stays, and both are named.
        at_emails(&mut st);
        typed(&mut st, ".tr");
        save("third@example.test");
        windows.pause(&mut st);
        assert_eq!(shown(&st), "other@example.test.tr", "still being typed");
        super::super::close_settings(&mut st);
        windows.used(&st, "third@example.test");
        let said = format!("{:?}", st.info.take().expect("it is said"));
        assert!(said.contains("third@example.test") && said.contains("other@example.test.tr"), "{said}");

        // The same before this window has read the other one's.
        at_emails(&mut st);
        typed(&mut st, ".tr");
        save("fourth@example.test");
        press(&mut st, KeyName::Enter, None);
        assert_eq!(windows.on_disk(), "fourth@example.test");
        assert!(st.info.take().is_some(), "it is said");
        assert_ne!(st.remote.readers(), ["third@example.test.tr"]);
        windows.pause(&mut st);
        windows.used(&st, "fourth@example.test");
    }
}
