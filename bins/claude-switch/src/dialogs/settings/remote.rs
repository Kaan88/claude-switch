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
        Row::text(EMAILS, "Your email", settings.emails.clone())
            .help("Only this sign-in address can read. Separate several with commas."),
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
    st.configure_remote();
    st.save_config();

    let rows = rows(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == NAME
    {
        settings.form.set_rows(rows);
    }
}
