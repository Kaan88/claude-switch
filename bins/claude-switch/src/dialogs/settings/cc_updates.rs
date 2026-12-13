//! Settings › Claude Code › Updates: Claude Code updated at Switch's start to checked versions
//! (`crate::cc_update`), or with that off the installed one as it is, and the one base address it
//! is looked up at.
use super::{AppState, Dialog, Row};
use claude_switch_core::config::{DEFAULT_UPDATE_BASE, check_base};
use claude_switch_core::settings_sync::updater;
use mdshared_ui::settings::Value;

pub(crate) const UPDATES: &str = "Claude Code › Updates";
pub(super) const SET_AT_START: u32 = 4100;
pub(super) const SET_BASE: u32 = 4101;
pub(super) const SAVE_BASE: u32 = 4102;
pub(super) const RESET_BASE: u32 = 4103;
/// The read-only row of what the start's check found.
pub(super) const FOUND: u32 = 4104;
pub(super) const SET_UPDATER_OFF: u32 = 4105;
/// The read-only row of the versions the open tabs run.
pub(super) const TABS: u32 = 4106;
pub(super) const SET_APP_AT_START: u32 = 4107;
pub(super) const CHECK_APP: u32 = 4108;
/// "Run the tabs on Switch's own copy" (`crate::cc_update::own`).
pub(super) const SET_OWN_COPY: u32 = 4109;
const LAST: u32 = 4110;

pub(super) fn owns(id: u32) -> bool {
    (SET_AT_START..LAST).contains(&id)
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let cc = &st.cc_update;
    let base = cc.typed_base.clone().unwrap_or_else(|| st.config.updates.base.clone());
    let installed = cc.installed.as_ref().map_or_else(|| "not read".to_owned(), ToString::to_string);
    let newest = cc.newest().map_or_else(|| "not known".to_owned(), ToString::to_string);
    let found = if cc.own {
        format!("Switch's copy {installed} · newest tested {newest}")
    } else {
        format!("Installed {installed} · newest tested {newest}")
    };
    let mut found = Row::choice(FOUND, "At this start", &[found.as_str()], 0);
    if let Some(outcome) = &cc.outcome {
        found = found.help(outcome.clone());
    } else if cc.checked_ms.is_some() {
        found = found.help(if cc.looked_up {
            "Looked up at this start."
        } else {
            "From a lookup less than 3 hours before."
        });
    }
    let mut rows = vec![
        Row::header("Claude Switch"),
        Row::toggle(SET_APP_AT_START, "Auto-update Claude Switch", st.config.updates.app)
            .help("Checks when you open Claude Switch."),
        Row::action(CHECK_APP, concat!("Version ", env!("CARGO_PKG_VERSION")), st.switch_update.label()),
    ];
    if let Some(feedback) = &st.switch_update.feedback {
        rows.push(Row::header(feedback));
    }
    rows.extend([
        Row::header("Claude Code at startup"),
        Row::toggle(SET_AT_START, "Update Claude Code to the newest tested version", st.config.updates.claude_code)
            .help(if st.config.updates.claude_code {
                "Tested with this Switch version. Done before the tabs open; never a downgrade."
            } else {
                "Your installed version; an unchecked one is warned about, never blocked."
            }),
        Row::toggle(SET_OWN_COPY, "Run the tabs on Switch's own copy", st.config.updates.own_copy).help(
            if crate::cc_update::own::platform().is_none() {
                crate::cc_update::own::UNSUPPORTED
            } else if st.config.updates.own_copy {
                "Installed in Switch's settings folder at startup. Claude tabs require this copy."
            } else {
                "The system's Claude Code is updated and run."
            },
        ),
        found,
        Row::header("Where updates are looked up"),
        Row::text(SET_BASE, "Address", base)
            .placeholder(DEFAULT_UPDATE_BASE)
            .help("HTTPS, or a folder for Claude Code."),
        Row::action(SAVE_BASE, "Use the address above", "Save"),
        Row::action(RESET_BASE, "GitHub, the default", "Reset"),
        Row::header("Claude Code's own updater"),
    ]);
    let state = updater_state(st);
    let help = match &state {
        Some(s) if !s.unreadable.is_empty() => format!("{} settings file(s) could not be read.", s.unreadable.len()),
        Some(s) if !s.off.is_empty() && !s.on.is_empty() => {
            format!("Off in {} of {} accounts.", s.off.len(), s.off.len() + s.on.len())
        }
        _ => "DISABLE_AUTOUPDATER in each account.".to_owned(),
    };
    let off = state.as_ref().is_some_and(|s| s.all_off());
    rows.push(Row::toggle(SET_UPDATER_OFF, "Claude Code updates off", off).help(help));
    let tabs = st.cc_tab_versions_line().unwrap_or_else(|| "No Claude tab read yet".to_owned());
    let said = if st.config.updates.claude_code {
        "A newer one than checked is said once."
    } else {
        "One not checked is said once."
    };
    rows.push(Row::choice(TABS, "Open tabs run", &[tabs.as_str()], 0).help(said));
    rows
}

/// Where the accounts stand with Claude Code's own updater (`None` in the demo).
fn updater_state(st: &AppState) -> Option<updater::State> {
    match &st.source {
        crate::source::Source::Real(_) => Some(updater::state(&st.config)),
        crate::source::Source::Demo => None,
    }
}

/// "Claude Code updates off": the one key in every account, through the settings sync.
fn set_updater(st: &mut AppState, off: bool) {
    let crate::source::Source::Real(roots) = &st.source else { return };
    match updater::set(roots, &st.config, off) {
        Ok(written) if written.failed.is_empty() => {
            let text = match (off, written.written.is_empty()) {
                (true, true) => "Claude Code's own updates were already off in every account.",
                (true, false) => {
                    "Claude Code's own updates are off in every account; the replaced files were backed up."
                }
                (false, true) => "Claude Code's own updates were already on in every account.",
                (false, false) => "Claude Code's own updates are on again; the replaced files were backed up.",
            };
            st.toast(text.into(), std::time::Instant::now());
        }
        Ok(written) => {
            let why: Vec<String> = written
                .failed
                .iter()
                .map(|f| format!("{}: {}", st.account_name(&f.slug), f.why.trim_end_matches('.')))
                .collect();
            st.warn("Not every account was changed", format!("{}.", why.join("; ")));
        }
        Err(e) => st.error("Claude Code's updates were not changed", e.to_string()),
    }
}

/// A change on the page. The address is kept as typed and saved only by Save, so typing does no
/// work.
pub(super) fn apply(st: &mut AppState, id: u32, value: Option<Value>) {
    match (id, value) {
        (SET_APP_AT_START, Some(Value::Bool(on))) => {
            st.config.updates.app = on;
            st.save_config();
        }
        (CHECK_APP, None) => st.switch_update_action(std::time::Instant::now()),
        (SET_AT_START, Some(Value::Bool(on))) => {
            st.config.updates.claude_code = on;
            // JSON mode follows at once; the start-up update from the next start.
            st.cc_follow_base();
            st.save_config();
        }
        (SET_OWN_COPY, Some(Value::Bool(true))) if crate::cc_update::own::platform().is_none() => {
            st.toast(crate::cc_update::own::UNSUPPORTED.into(), std::time::Instant::now());
        }
        (SET_OWN_COPY, Some(Value::Bool(on))) => {
            st.config.updates.own_copy = on;
            // Tabs started from now on require the copy. It is installed at startup.
            st.cc_follow_base();
            st.save_config();
        }
        (SET_UPDATER_OFF, Some(Value::Bool(off))) => set_updater(st, off),
        (SET_BASE, Some(Value::Text(text))) => {
            st.cc_update.typed_base = Some(text);
            return;
        }
        (SAVE_BASE, None) => {
            let typed = st.cc_update.typed_base.clone().unwrap_or_else(|| st.config.updates.base.clone());
            match check_base(&typed) {
                Ok(base) => {
                    st.config.updates.base = base;
                    st.cc_update.typed_base = None;
                    st.cc_follow_base();
                    st.save_config();
                    st.toast("Update address saved.".into(), std::time::Instant::now());
                }
                Err(why) => st.error("The update address was not saved", why),
            }
        }
        (RESET_BASE, None) => {
            st.config.updates.base = DEFAULT_UPDATE_BASE.into();
            st.cc_update.typed_base = None;
            st.cc_follow_base();
            st.save_config();
        }
        _ => return,
    }
    refresh(st);
}

pub(crate) fn refresh(st: &mut AppState) {
    if matches!(&st.dialog, Some(Dialog::Settings(settings)) if settings.category() == UPDATES) {
        let rows = rows(st);
        if let Some(Dialog::Settings(settings)) = &mut st.dialog {
            settings.form.set_rows(rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn the_address_is_kept_as_typed_and_saved_only_when_it_is_one() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        assert!(st.config.updates.claude_code, "on by default");
        apply(&mut st, SET_BASE, Some(Value::Text("http://plain.example".into())));
        assert_eq!(st.config.updates.base, DEFAULT_UPDATE_BASE, "typing saves nothing");
        apply(&mut st, SAVE_BASE, None);
        assert_eq!(st.config.updates.base, DEFAULT_UPDATE_BASE, "not an https address");
        assert!(st.info.is_some());
        apply(&mut st, SET_BASE, Some(Value::Text(" https://mirror.example/cs/ ".into())));
        apply(&mut st, SAVE_BASE, None);
        assert_eq!(st.config.updates.base, "https://mirror.example/cs");
        apply(&mut st, RESET_BASE, None);
        assert_eq!(st.config.updates.base, DEFAULT_UPDATE_BASE);
        apply(&mut st, SET_AT_START, Some(Value::Bool(false)));
        assert!(!st.config.updates.claude_code);
        assert!(st.cc_json_refusal(Some("0.0.1")).is_none(), "JSON mode follows the switch at once");
        apply(&mut st, SET_AT_START, Some(Value::Bool(true)));
        assert!(st.config.updates.claude_code && st.cc_json_refusal(Some("0.0.1")).is_some());
        apply(&mut st, SET_AT_START, Some(Value::Bool(false)));
        assert!(st.config.updates.app);
        apply(&mut st, SET_APP_AT_START, Some(Value::Bool(false)));
        assert!(!st.config.updates.app);
        assert!(!st.config.updates.own_copy, "Switch's own copy is off by default");
        apply(&mut st, SET_OWN_COPY, Some(Value::Bool(true)));
        assert!(st.config.updates.own_copy);
        assert_eq!(crate::cc_update::own::in_use(), None, "the demo runs no Claude Code");
    }
}
