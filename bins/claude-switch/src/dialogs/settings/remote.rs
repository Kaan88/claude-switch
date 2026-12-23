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
    vec![
        Row::toggle(ENABLED, "Phone view", settings.enabled)
            .help(st.remote.error.as_deref().unwrap_or("Read-only access to native tabs through Cloudflare Access.")),
        Row::text(PORT, "Local port", settings.port.clone()),
        Row::text(HOSTNAME, "Hostname", settings.hostname.clone()),
        Row::text(TEAM, "Team domain", settings.team_domain.clone()),
        Row::text(AUD, "App AUD", settings.audience.clone()),
        Row::text(EMAILS, "Your email", settings.emails.clone()).help("Nobody else can read. Separate with commas."),
    ]
}

pub(super) fn apply(st: &mut AppState, id: u32, value: Value) {
    if st.config_damaged || st.source.is_demo() {
        return;
    }
    let settings = &mut st.config.remote;
    match (id, value) {
        (ENABLED, Value::Bool(enabled)) => settings.enabled = enabled,
        (PORT, Value::Text(port)) => settings.port = port,
        (HOSTNAME, Value::Text(host)) => settings.hostname = host,
        (TEAM, Value::Text(team)) => settings.team_domain = team,
        (AUD, Value::Text(audience)) => settings.audience = audience,
        (EMAILS, Value::Text(emails)) => settings.emails = emails,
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
}
