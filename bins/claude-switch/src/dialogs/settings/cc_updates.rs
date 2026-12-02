//! Settings › Claude Code › Updates: Claude Code updated at Switch's start to checked versions
//! (`crate::cc_update`), and the one base address it is looked up at.
use super::{AppState, Dialog, Row};
use claude_switch_core::config::{DEFAULT_UPDATE_BASE, check_base};
use mdshared_ui::settings::Value;

pub(crate) const UPDATES: &str = "Claude Code › Updates";
pub(super) const SET_AT_START: u32 = 4100;
pub(super) const SET_BASE: u32 = 4101;
pub(super) const SAVE_BASE: u32 = 4102;
pub(super) const RESET_BASE: u32 = 4103;
/// The read-only row of what the start's check found.
pub(super) const FOUND: u32 = 4104;
const LAST: u32 = 4110;

pub(super) fn owns(id: u32) -> bool {
    (SET_AT_START..LAST).contains(&id)
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let cc = &st.cc_update;
    let base = cc.typed_base.clone().unwrap_or_else(|| st.config.updates.base.clone());
    let installed = cc.installed.as_ref().map_or_else(|| "not read".to_owned(), ToString::to_string);
    let newest = cc.newest().map_or_else(|| "not known".to_owned(), ToString::to_string);
    let found = format!("Installed {installed} · newest checked {newest}");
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
    vec![
        Row::header("At Switch's start"),
        Row::toggle(SET_AT_START, "Update to the newest checked version", st.config.updates.claude_code)
            .help("Before the tabs open; never a downgrade."),
        found,
        Row::header("Where updates are looked up"),
        Row::text(SET_BASE, "Address", base)
            .placeholder(DEFAULT_UPDATE_BASE)
            .help("https, or a folder. Read at the next start."),
        Row::action(SAVE_BASE, "Use the address above", "Save"),
        Row::action(RESET_BASE, "GitHub, the default", "Reset"),
    ]
}

/// A change on the page. The address is kept as typed and saved only by Save, so typing does no
/// work.
pub(super) fn apply(st: &mut AppState, id: u32, value: Option<Value>) {
    match (id, value) {
        (SET_AT_START, Some(Value::Bool(on))) => {
            st.config.updates.claude_code = on;
            st.save_config();
        }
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
                    st.save_config();
                    st.toast(
                        "The update address is saved; it is read at the next start.".into(),
                        std::time::Instant::now(),
                    );
                }
                Err(why) => st.error("The update address was not saved", why),
            }
        }
        (RESET_BASE, None) => {
            st.config.updates.base = DEFAULT_UPDATE_BASE.into();
            st.cc_update.typed_base = None;
            st.save_config();
        }
        _ => return,
    }
    refresh(st);
}

pub(crate) fn refresh(st: &mut AppState) {
    let rows = rows(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == UPDATES
    {
        settings.form.set_rows(rows);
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
    }
}
