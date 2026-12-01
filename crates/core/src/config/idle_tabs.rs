//! Settings › Sessions: what Switch does with Claude tabs that sit idle (owner, 2026-12-01: "memory
//! usage is too high with 4-5 tabs open"). Stored under `idleTabs` in the settings file:
//!
//! ```json
//! "idleTabs": {"trim": true, "sleepMinutes": 0}
//! ```
//!
//! Every key is optional; a missing or wrong one gives its default.

use serde_json::{Value, json};

/// The times Settings offers for sleeping an idle tab, in minutes; 0 is off.
pub const SLEEP_CHOICES: [u16; 6] = [0, 15, 30, 60, 120, 240];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdleTabs {
    /// Give an idle tab's memory back to Windows (its process keeps running). On by default: it
    /// costs only page-ins when the tab is used again.
    pub trim: bool,
    /// End an idle tab's Claude Code after this many minutes and resume it when the tab is shown;
    /// 0, the default, never does.
    pub sleep_minutes: u16,
}

impl Default for IdleTabs {
    fn default() -> Self {
        Self { trim: true, sleep_minutes: 0 }
    }
}

impl IdleTabs {
    pub(super) fn read(v: &Value) -> Self {
        let d = Self::default();
        let trim = v.get("trim").and_then(Value::as_bool).unwrap_or(d.trim);
        // A time this version does not offer (from a newer one, or typed by hand) is kept when it
        // is a sensible one: a minute at least, a day at most.
        let sleep_minutes = v
            .get("sleepMinutes")
            .and_then(Value::as_u64)
            .filter(|m| *m == 0 || (1..=24 * 60).contains(m))
            .map_or(d.sleep_minutes, |m| m as u16);
        Self { trim, sleep_minutes }
    }

    pub(super) fn json(&self) -> Value {
        json!({"trim": self.trim, "sleepMinutes": self.sleep_minutes})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_tab_settings_read_their_defaults_and_keep_what_was_saved() {
        assert_eq!(IdleTabs::read(&Value::Null), IdleTabs { trim: true, sleep_minutes: 0 });
        let saved = IdleTabs { trim: false, sleep_minutes: 30 };
        assert_eq!(IdleTabs::read(&saved.json()), saved);
        let odd = json!({"trim": "yes", "sleepMinutes": 100000});
        assert_eq!(IdleTabs::read(&odd), IdleTabs::default(), "wrong values give the defaults");
        assert_eq!(IdleTabs::read(&json!({"sleepMinutes": 45})).sleep_minutes, 45);
    }
}
