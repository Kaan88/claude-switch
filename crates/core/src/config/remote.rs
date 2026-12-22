use serde_json::{Value, json};

pub const REMOTE_PORT: u16 = 47615;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub enabled: bool,
    // Keep the value typed in Settings so an invalid port cannot silently enable another port.
    pub port: String,
    pub hostname: String,
    pub team_domain: String,
    pub audience: String,
    /// The addresses that may read, as typed. With none, nobody may.
    pub emails: String,
}

impl Default for Remote {
    fn default() -> Self {
        Self {
            enabled: false,
            port: REMOTE_PORT.to_string(),
            hostname: String::new(),
            team_domain: String::new(),
            audience: String::new(),
            emails: String::new(),
        }
    }
}

impl Remote {
    pub(super) fn read(value: &Value) -> Self {
        Self {
            enabled: value["enabled"].as_bool().unwrap_or_default(),
            port: match &value["port"] {
                Value::Null => REMOTE_PORT.to_string(),
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            hostname: value["hostname"].as_str().unwrap_or_default().to_owned(),
            team_domain: value["teamDomain"].as_str().unwrap_or_default().to_owned(),
            audience: value["audience"].as_str().unwrap_or_default().to_owned(),
            emails: value["emails"].as_str().unwrap_or_default().to_owned(),
        }
    }

    pub(super) fn json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "port": self.port,
            "hostname": self.hostname,
            "teamDomain": self.team_domain,
            "audience": self.audience,
            "emails": self.emails,
        })
    }
}

#[test]
fn readers_survive_saving_and_are_empty_in_older_settings() {
    let mut remote = Remote { enabled: true, emails: "me@example.test".into(), ..Remote::default() };
    assert_eq!(Remote::read(&remote.json()), remote);
    remote.emails.clear();
    let mut older = remote.json();
    older.as_object_mut().unwrap().remove("emails");
    assert_eq!(Remote::read(&older), remote);
}
