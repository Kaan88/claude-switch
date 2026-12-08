//! What the tray says and offers, the same on every system: the events the tray and the notices
//! send the app, and the tray menu's model (the running sessions, then New session, Open window,
//! Quit). The Windows tray builds its menu from it when it is opened; the Linux tray keeps the
//! desktop's copy of it current (the menu is drawn by the panel there).

/// What the tray or a notice did. Each system sends only some of these.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)] // Windows sends the first five, Linux the last three.
pub enum Event {
    /// Windows: the menu was asked for, at this point of the screen (or the pointer's).
    Menu(Option<(i32, i32)>),
    /// A click on the icon: show the window.
    Open,
    /// Windows: the balloon shown was clicked.
    BalloonClick,
    /// Windows: the balloon shown went away.
    BalloonDone,
    /// Windows: Explorer restarted, the icon is gone.
    ExplorerRestarted,
    /// Linux: an item of the panel's menu was chosen.
    Chosen(Choice),
    /// Linux: a notice was clicked; the tab it was about, if any.
    NoticeClicked(Option<u64>),
    /// Linux: something waits in `Tray::events`, which turns it into the events above.
    Pending,
}

/// An item of the tray menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    /// A running session's tab: show it.
    Tab(u64),
    NewSession,
    OpenWindow,
    Quit,
}

/// The menu: one row per running session (its tab and name), then the app's own three.
pub fn entries(tabs: impl IntoIterator<Item = (u64, String)>) -> Vec<(Choice, String)> {
    let mut entries = tabs.into_iter().map(|(id, name)| (Choice::Tab(id), name)).collect::<Vec<_>>();
    entries.extend([
        (Choice::NewSession, "New session".to_owned()),
        (Choice::OpenWindow, "Open window".to_owned()),
        (Choice::Quit, "Quit".to_owned()),
    ]);
    entries
}

/// Ids at and above this are tabs; below it the app's own items.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
const TAB_BASE: u32 = 16;

/// The id an item has in the Linux menu: it names the item, not its row, so the app reads a
/// choice by what it is. (The panel itself sees the toolkit's row numbers, which a change of the
/// menu renumbers; `tray_linux.rs` keeps the app's own items in rows that do not move.) `None`
/// for a tab whose id does not fit.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub fn id(choice: Choice) -> Option<u32> {
    match choice {
        Choice::NewSession => Some(1),
        Choice::OpenWindow => Some(2),
        Choice::Quit => Some(3),
        Choice::Tab(tab) => u32::try_from(tab).ok()?.checked_add(TAB_BASE),
    }
}

/// The item an id of [`id`] stands for.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub fn choice(id: u32) -> Option<Choice> {
    match id {
        1 => Some(Choice::NewSession),
        2 => Some(Choice::OpenWindow),
        3 => Some(Choice::Quit),
        id => id.checked_sub(TAB_BASE).map(|tab| Choice::Tab(u64::from(tab))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_sessions_come_first_then_the_apps_own_items() {
        let menu = entries([(4, "Build notes".to_owned()), (9, "Fix & ship".to_owned())]);
        assert_eq!(
            menu,
            [
                (Choice::Tab(4), "Build notes".to_owned()),
                (Choice::Tab(9), "Fix & ship".to_owned()),
                (Choice::NewSession, "New session".to_owned()),
                (Choice::OpenWindow, "Open window".to_owned()),
                (Choice::Quit, "Quit".to_owned()),
            ]
        );
    }

    #[test]
    fn with_no_session_running_the_menu_still_has_its_three_items() {
        let menu = entries([]);
        assert_eq!(
            menu.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            [Choice::NewSession, Choice::OpenWindow, Choice::Quit]
        );
    }

    #[test]
    fn every_item_comes_back_from_its_id() {
        for c in [Choice::NewSession, Choice::OpenWindow, Choice::Quit, Choice::Tab(0), Choice::Tab(7)] {
            assert_eq!(choice(id(c).unwrap()), Some(c), "{c:?}");
        }
        let last = u64::from(u32::MAX - TAB_BASE);
        assert_eq!(choice(id(Choice::Tab(last)).unwrap()), Some(Choice::Tab(last)));
    }

    #[test]
    fn ids_name_items_not_their_place_in_the_list() {
        // The same tab keeps its id when a tab before it closes.
        let before = entries([(2, "a".to_owned()), (5, "b".to_owned())]);
        let after = entries([(5, "b".to_owned())]);
        assert_eq!(id(before[1].0), id(after[0].0));
        // And the app's own items do not move when sessions come and go.
        assert_eq!(id(before[2].0), id(after[1].0));
    }

    #[test]
    fn a_tab_id_too_large_for_the_menu_has_no_id_and_unknown_ids_mean_nothing() {
        assert_eq!(id(Choice::Tab(u64::from(u32::MAX))), None);
        assert_eq!(id(Choice::Tab(u64::MAX)), None);
        assert_eq!(choice(0), None);
        assert_eq!(choice(TAB_BASE - 1), None);
    }
}
