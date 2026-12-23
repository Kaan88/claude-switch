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
            st.remote.type_emails(emails, std::time::Instant::now());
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

/// Uses the typed addresses once their field does not have the keyboard any more, however it was
/// left: Tab, a press elsewhere, another page, Settings closed.
pub(crate) fn left(st: &mut AppState) {
    let typing = matches!(&st.dialog, Some(Dialog::Settings(page)) if page.focused_text_id() == Some(EMAILS));
    if !typing {
        use_typed_emails(st);
    }
}

/// Saves the typed addresses, if there are any, and lets them read from now on. Enter does.
pub(crate) fn use_typed_emails(st: &mut AppState) {
    let Some(emails) = st.remote.take_typed_emails() else { return };
    if !st.config_damaged && st.config.remote.emails != emails {
        st.config.remote.emails = emails;
        if st.config.remote.enabled {
            st.configure_remote();
        }
        st.save_config();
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

    /// Half of an address can be somebody else's.
    #[test]
    fn a_typed_address_reads_nothing_before_enter_or_the_next_field() {
        use mdshared_ui::keys::KeyName;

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
        let window = || {
            let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
            st.configure_remote();
            st
        };
        let press = |st: &mut AppState, key: KeyName, text: Option<&str>| {
            crate::dialogs::key(st, Instant::now(), &key, Default::default(), text);
        };
        let open = |st: &mut AppState| {
            st.dialog = Some(crate::dialogs::settings_page(st, Some(NAME)));
            for _ in 0..20 {
                if matches!(&st.dialog, Some(Dialog::Settings(page)) if page.focused_text_id() == Some(EMAILS)) {
                    return press(st, KeyName::End, None);
                }
                press(st, KeyName::Tab, None);
            }
            panic!("the field was not reached");
        };
        let shown = |st: &AppState| match &st.dialog {
            Some(Dialog::Settings(page)) => page.form.value(EMAILS),
            _ => None,
        };
        let text = |emails: &str| Some(Value::Text(emails.into()));
        let on_disk = || config::saved_remote(&roots).unwrap().emails;
        let mut now = Instant::now();
        let mut pause = || {
            now += Duration::from_secs(10);
            now
        };

        let (mut st, mut other) = (window(), window());
        open(&mut st);
        press(&mut st, KeyName::Char('m'), Some("m"));
        for _ in 0..3 {
            st.remote_tick(pause());
            other.remote_tick(pause());
        }
        assert_eq!(shown(&st), text("me@example.com"), "what was typed stays in the field");
        assert_eq!((st.config.remote.emails.as_str(), on_disk().as_str()), ("me@example.co", "me@example.co"));
        assert_eq!(st.remote.readers(), ["me@example.co"]);
        assert_eq!(other.config.remote.emails, "me@example.co");
        press(&mut st, KeyName::Enter, None);
        assert_eq!((st.remote.readers(), on_disk().as_str()), (vec!["me@example.com".to_owned()], "me@example.com"));
        assert_eq!(shown(&st), text("me@example.com"));
        for _ in 0..3 {
            other.remote_tick(pause());
        }
        assert_eq!(other.config.remote.emails, "me@example.com");

        // The next field, Settings closed, and another dialog in its place.
        press(&mut st, KeyName::Char('.'), Some("."));
        press(&mut st, KeyName::Char('x'), Some("x"));
        press(&mut st, KeyName::Tab, None);
        assert_eq!(
            (st.remote.readers(), on_disk().as_str()),
            (vec!["me@example.com.x".to_owned()], "me@example.com.x")
        );
        open(&mut st);
        press(&mut st, KeyName::Char('y'), Some("y"));
        press(&mut st, KeyName::Escape, None);
        assert!(st.dialog.is_none());
        assert_eq!(
            (st.remote.readers(), on_disk().as_str()),
            (vec!["me@example.com.xy".to_owned()], "me@example.com.xy")
        );
        open(&mut st);
        press(&mut st, KeyName::Char('z'), Some("z"));
        st.dialog = None;
        assert!(st.remote.deadline().unwrap() <= Instant::now() + Duration::from_secs(1));
        st.remote_tick(pause());
        assert_eq!(
            (st.remote.readers(), on_disk().as_str()),
            (vec!["me@example.com.xyz".to_owned()], "me@example.com.xyz")
        );
    }
}
