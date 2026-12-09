//! The notification area on Linux: a StatusNotifierItem (KDE Plasma's tray) through the toolkit's
//! `tray`, and notices through the desktop's notification server (`mdshared_ui::notify`,
//! `org.freedesktop.Notifications`). The same interface as the Windows tray (`tray.rs`), so the
//! app's call sites do not change; what differs:
//!
//! - The menu is the panel's own, drawn from a copy kept current ([`Tray::set_menu`]); a choice
//!   comes back as [`Event::Chosen`], not from a menu the app opens. The app's own items come
//!   first there: the toolkit numbers the panel's rows afresh with every change and reads a click
//!   against the menu it holds then, so a click in a menu drawn just before a session ended would
//!   land on the row below. With New session, Open window and Quit on top, their rows never move,
//!   and a late click on a session row at worst shows another session.
//! - Notices do not need the icon, and the notification server queues them: there is no balloon
//!   to wait for. A click on one comes back as [`Event::NoticeClicked`] with its tab.
//! - Everything the bus says arrives as [`Event::Pending`]; [`Tray::events`] turns it into the
//!   events above.
//! - A Wayland window cannot be hidden (winit's `set_visible` does nothing there), so closing to
//!   the tray minimizes it instead ([`hide`]). Nor can the app bring it back (winit's
//!   `focus_window` is empty there and un-minimizing is ignored): [`show`], run on the person's
//!   click, asks the compositor to activate it. [`flash`] does nothing there (its request would
//!   be the same activation, unasked), so a notice for a window not in front goes to the
//!   notification server instead ([`flash_signals`]).
//!
//! Neither the icon nor the notification server is waited for on the UI thread: both are made
//! with the toolkit's `new_background`, which asks the bus on a thread of its own and wakes the
//! app when the answer comes. The toolkit registers the icon again by itself (a watcher that comes
//! up after the app at login, a panel that restarts), so [`Tray::enabled`] turns true or false
//! later with a wake, and the app shows a window hidden to a tray that went away
//! (`sync_tray`). A notice counts as shown only while the server is known to be there: sent
//! before its first answer, it also falls back, and with no server one is sent again only once
//! every [`RETRY`] ([`Tray::send_notice`]).
//!
//! Not yet (toolkit roadmap W10): the XDG activation token the panel and the notification server
//! hand over is not passed on, which is what bringing the window forward on Wayland needs.
//!
//! macOS uses this module too: the toolkit's `tray` is an `NSStatusItem` in the menu bar there
//! (made on the main thread, which is the one `sync` runs on), its menu opens on a secondary
//! click or a Control-click, and a primary click is [`Event::Open`]. The toolkit has no
//! notifications on macOS yet (`notify` answers `Unsupported`, asked again every [`RETRY`]), so
//! notices fall back as where there is no notification server.
//!
//! The icon is the logo's two arrows alone, white on transparency ([`glyph`]): the menu bar's
//! icons and Plasma's dark panel draw theirs in one colour. On macOS it is a template icon, which
//! the system colours for the menu bar (white on a dark one, black on a light one).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdshared_ui::menu::{Item, escape_access};
use mdshared_ui::notify::{self, Notification, Notifier};
use mdshared_ui::tray as sni;
use winit::window::Window;

pub use crate::tray_menu::Event;
use crate::tray_menu::{self, Choice};

const NAME: &str = "Claude Switch";
/// The desktop file's name, which the notification server takes the icon and settings from.
const APP_ID: &str = "claude-switch";
/// How long a tray or a notifier that could not be made at all (`Unsupported` on macOS, a thread
/// that did not start) is not made again. A missing watcher or server is not that: the toolkit
/// keeps asking for those on its own thread.
const RETRY: Duration = Duration::from_secs(60);
/// Click targets kept for notices shown. A notice that times out says nothing, so the oldest go.
const KEPT: usize = 32;

type Send = Arc<dyn Fn(Event) + std::marker::Send + Sync>;

#[derive(Default)]
pub struct Tray {
    send: Option<Send>,
    icon: Option<sni::Tray>,
    notifier: Option<Notifier>,
    /// The tooltip and the menu last given to the icon.
    tip: Option<String>,
    menu: Vec<(Choice, String)>,
    /// When making the icon last failed.
    failed_at: Option<Instant>,
    /// When making the notifier last failed.
    notifier_failed_at: Option<Instant>,
    /// When a notice was last sent.
    sent_at: Option<Instant>,
    /// The notices shown and what a click on each shows, oldest first.
    notices: VecDeque<(notify::Id, Option<u64>)>,
    /// The usage notice shown, which the app may take back.
    usage: Option<notify::Id>,
}

impl Tray {
    pub fn attach(&mut self, _window: &Window, send: impl Fn(Event) + std::marker::Send + Sync + 'static) {
        if self.send.is_some() {
            return;
        }
        self.send = Some(Arc::new(send));
        self.reach_notifier();
    }

    /// The notifier, made again once a while has passed since it could not be made.
    fn reach_notifier(&mut self) -> Option<&mut Notifier> {
        if self.notifier.is_none() && self.notifier_failed_at.is_none_or(|at| at.elapsed() >= RETRY) {
            let wake = self.send.clone()?;
            let identity = notify::Identity { name: NAME, app_id: APP_ID, icon: None };
            self.notifier = crate::keytrace::time("notifier_new", || {
                Notifier::new_background(&identity, move || wake(Event::Pending)).ok()
            });
            self.notifier_failed_at = self.notifier.is_none().then(Instant::now);
        }
        self.notifier.as_mut()
    }

    /// Whether the panel shows the icon: false until its watcher answered, and while it is gone.
    pub fn enabled(&self) -> bool {
        self.icon.as_ref().is_some_and(|icon| icon.presence() == sni::Presence::Shown)
    }

    /// Whether the icon is still waiting for the watcher's first answer: closing to the tray
    /// then minimizes instead of quitting.
    pub fn pending(&self) -> bool {
        self.icon.as_ref().is_some_and(|icon| icon.presence() == sni::Presence::Unknown)
    }

    /// Sends `notification`: its id, and whether it is known to be shown (the server answered
    /// the last call). The toolkit asks the server again only when a notice is sent, so with no
    /// server known one is still sent once every [`RETRY`] (a server that starts after the app);
    /// until then none is. Not known to be shown, the app falls back as well (a toast).
    fn send_notice(&mut self, notification: &Notification) -> Option<(notify::Id, bool)> {
        let last = self.sent_at;
        let notifier = self.reach_notifier()?;
        let availability = notifier.availability();
        if availability == notify::Availability::Unavailable && last.is_some_and(|at| at.elapsed() < RETRY) {
            return None;
        }
        let id = crate::keytrace::time("notify_show", || notifier.show(notification)).ok()?;
        self.sent_at = Some(Instant::now());
        Some((id, availability == notify::Availability::Available))
    }

    /// `force` changes nothing here: the menu is the panel's and the tooltip is sent on change, and
    /// an icon that could not be made is not made again before [`RETRY`] even when closing asks.
    /// Nothing here waits for the bus: a watcher that hangs freezes no click on the close button.
    pub fn sync(&mut self, enabled: bool, tip: String, _force: bool) {
        let Some(send) = &self.send else { return };
        if !enabled {
            // Dropping it takes the icon away.
            self.icon = None;
            self.tip = None;
            self.menu.clear();
            self.failed_at = None;
            return;
        }
        if self.icon.is_none() {
            if self.failed_at.is_some_and(|at| at.elapsed() < RETRY) {
                return;
            }
            let wake = send.clone();
            let identity = sni::Identity { name: NAME, id: APP_ID };
            let made = crate::keytrace::time("tray_new", || {
                glyph(TRAY_SIZE)
                    .and_then(|icon| sni::Tray::new_background(&identity, &icon, move || wake(Event::Pending)).ok())
            });
            match made {
                Some(mut icon) => {
                    // macOS only: a template image at the menu bar's 18 points, on one and two
                    // pixels a point. Elsewhere this does nothing. Refused, the white one stays.
                    if let (Some(one), Some(two)) = (glyph(18), glyph(36)) {
                        _ = icon.set_template_icon(&[one, two]);
                    }
                    self.icon = Some(icon);
                    self.failed_at = None;
                }
                None => {
                    self.failed_at = Some(Instant::now());
                    return;
                }
            }
        }
        if self.tip.as_deref() != Some(tip.as_str())
            && let Some(icon) = &mut self.icon
        {
            // Kept even when refused, so a refusal is not sent again on every tick.
            _ = crate::keytrace::time("tray_tooltip", || icon.set_tooltip(&tip));
            self.tip = Some(tip);
        }
    }

    /// Keeps the panel's copy of the menu current. Only a change goes over the bus.
    pub fn set_menu(&mut self, entries: Vec<(Choice, String)>) {
        let Some(icon) = &mut self.icon else { return };
        if entries == self.menu {
            return;
        }
        _ = crate::keytrace::time("tray_menu", || icon.set_menu(&menu_items(&entries)));
        self.menu = entries;
    }

    /// What the icon and the notices said since the last call.
    pub fn events(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        if let Some(icon) = &self.icon {
            for event in icon.events() {
                match event {
                    sni::Event::Clicked => out.push(Event::Open),
                    sni::Event::Chosen(id) => out.extend(tray_menu::choice(id).map(Event::Chosen)),
                    sni::Event::MiddleClicked => {}
                }
            }
        }
        let notified = self.notifier.as_ref().map(Notifier::events).unwrap_or_default();
        for event in notified {
            match event {
                notify::Event::Clicked(id) => out.push(Event::NoticeClicked(self.forget(id).flatten())),
                notify::Event::Dismissed(id) => _ = self.forget(id),
                notify::Event::Action(..) => {}
            }
        }
        out
    }

    /// Forgets a notice that is gone; what a click on it would have shown, if it was known.
    fn forget(&mut self, id: notify::Id) -> Option<Option<u64>> {
        if self.usage == Some(id) {
            self.usage = None;
        }
        let at = self.notices.iter().position(|(shown, _)| *shown == id)?;
        self.notices.remove(at).map(|(_, tab)| tab)
    }

    fn remember(&mut self, id: notify::Id, tab: Option<u64>) {
        if self.notices.len() == KEPT {
            self.notices.pop_front();
        }
        self.notices.push_back((id, tab));
    }

    pub fn explorer_restarted(&mut self) {}

    /// Shows a notice; a click on it shows `tab`. False unless the notification server is known
    /// to be there (also when it was sent to a server not known yet), so the app falls back.
    pub fn notice(&mut self, title: &str, text: &str, tab: Option<u64>) -> bool {
        let notification = Notification { silent: true, ..Notification::new(title, text) };
        let Some((id, shown)) = self.send_notice(&notification) else { return false };
        self.remember(id, tab);
        shown
    }

    /// A usage warning: a newer one replaces the one shown, and `discard_usage_notices` takes it back.
    pub fn usage_notice(&mut self, title: &str, text: &str) -> bool {
        let notification = Notification { silent: true, tag: Some("usage".into()), ..Notification::new(title, text) };
        let Some((id, shown)) = self.send_notice(&notification) else { return false };
        if let Some(old) = self.usage.replace(id) {
            self.forget_quietly(old);
        }
        self.remember(id, None);
        shown
    }

    fn forget_quietly(&mut self, id: notify::Id) {
        self.notices.retain(|(shown, _)| *shown != id);
    }

    pub fn stuck_wake(&self) -> Option<Instant> {
        None
    }

    pub fn discard_usage_notices(&mut self) {
        let Some(id) = self.usage.take() else { return };
        self.forget_quietly(id);
        if let Some(notifier) = &mut self.notifier {
            _ = crate::keytrace::time("notify_close", || notifier.close(id));
        }
    }

    pub fn balloon_done(&mut self) -> Option<Option<u64>> {
        None
    }

    /// The panel opens its own menu; the app never asks for one here.
    pub fn menu(&self, _at: Option<(i32, i32)>, _labels: &[String]) -> Option<usize> {
        None
    }
}

/// The menu as the panel gets it: the app's own items first (their rows never move, see the
/// module's doc), a line, then the sessions; labels with `&` kept as text.
fn menu_items(entries: &[(Choice, String)]) -> Vec<Item<u32>> {
    let is_tab = |c: &Choice| matches!(c, Choice::Tab(_));
    let own = entries.iter().filter(|(c, _)| !is_tab(c));
    let tabs = entries.iter().filter(|(c, _)| is_tab(c));
    let mut items =
        own.filter_map(|(c, label)| Some(Item::new(tray_menu::id(*c)?, escape_access(label)))).collect::<Vec<_>>();
    let own_count = items.len();
    items.extend(tabs.filter_map(|(c, label)| Some(Item::new(tray_menu::id(*c)?, escape_access(label)))));
    if let Some(first_tab) = items.get_mut(own_count).filter(|_| own_count > 0) {
        first_tab.separator_before = true;
    }
    items
}

/// The side of the icon given to the tray; the panel scales it to its own size.
const TRAY_SIZE: u32 = 64;

/// The two arrows of `assets/logo.svg` (its 16-unit square), without the square behind them.
const ARROWS: [&[(f32, f32)]; 2] = [
    &[(3., 4.), (9., 4.), (9., 2.), (13., 5.), (9., 8.), (9., 6.), (3., 6.)],
    &[(13., 10.), (7., 10.), (7., 8.), (3., 11.), (7., 14.), (7., 12.), (13., 12.)],
];
/// The part of that square drawn: the arrows span 2 to 14 down, so one unit is left around them.
const VIEW: (f32, f32) = (1., 14.);

/// The tray icon: the logo's arrows in white on transparency, `size` pixels square, their edges
/// smoothed by 4 × 4 samples a pixel.
fn glyph(size: u32) -> Option<mdshared_text::image::Image> {
    const N: u32 = 4;
    let scale = VIEW.1 / size as f32;
    let mut rgba = Vec::with_capacity(size as usize * size as usize * 4);
    for y in 0..size {
        for x in 0..size {
            let mut hits = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let px = VIEW.0 + (x as f32 + (sx as f32 + 0.5) / N as f32) * scale;
                    let py = VIEW.0 + (y as f32 + (sy as f32 + 0.5) / N as f32) * scale;
                    hits += u32::from(ARROWS.iter().any(|arrow| inside(arrow, px, py)));
                }
            }
            let alpha = u8::try_from(hits * 255 / (N * N)).unwrap_or(u8::MAX);
            rgba.extend_from_slice(&[255, 255, 255, alpha]);
        }
    }
    mdshared_text::image::Image::new(size, size, rgba)
}

/// Whether the point is inside the polygon (even-odd rule).
fn inside(polygon: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut odd = false;
    let mut j = polygon.len() - 1;
    for (i, &(xi, yi)) in polygon.iter().enumerate() {
        let (xj, yj) = polygon[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            odd = !odd;
        }
        j = i;
    }
    odd
}

/// Marks the window as wanting attention without bringing it forward: an X11 urgency hint, a
/// bounce of the Dock icon on macOS. Nothing on Wayland, where winit's request is an
/// xdg-activation of the window, which a compositor such as KWin grants by focusing it: an
/// unsolicited notice must never ask for that. [`flash_signals`] says which; where it is false,
/// callers say it with a tray notice instead.
pub fn flash(window: &Window) {
    if flash_signals(window) {
        request_attention(window);
    }
}

/// Whether [`flash`] shows anything: false on Wayland, where it does nothing.
pub fn flash_signals(window: &Window) -> bool {
    !is_wayland(window)
}

fn request_attention(window: &Window) {
    window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
}

/// Takes the window off the screen for close to tray; true when it is hidden, false when it
/// could only be minimized (Wayland, where a window cannot be hidden).
pub fn hide(window: &Window) -> bool {
    if is_wayland(window) {
        window.set_minimized(true);
        return false;
    }
    window.set_visible(false);
    true
}

fn is_wayland(window: &Window) -> bool {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    matches!(window.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_)))
}

pub fn show(window: &Window) {
    if is_wayland(window) {
        // The app cannot raise or un-minimize its window there; it asks the compositor to
        // activate it, which is what the person asked for with the click.
        request_attention(window);
        return;
    }
    window.set_visible(true);
    if window.is_minimized() == Some(true) {
        window.set_minimized(false);
    }
    window.focus_window();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(items: &[Item<u32>]) -> Vec<(u32, String, bool)> {
        items.iter().map(|i| (i.id, i.label.clone(), i.separator_before)).collect()
    }

    #[test]
    fn the_panels_menu_keeps_ampersands_and_sets_the_apps_items_apart() {
        let entries = tray_menu::entries([(4, "Fix & ship".to_owned())]);
        let items = menu_items(&entries);
        assert_eq!(
            labels(&items),
            [
                (1, "New session".to_owned(), false),
                (2, "Open window".to_owned(), false),
                (3, "Quit".to_owned(), false),
                (tray_menu::id(Choice::Tab(4)).unwrap(), "Fix && ship".to_owned(), true),
            ]
        );
        let parsed = mdshared_ui::menu::parse_access(&items[3].label);
        assert_eq!(parsed.text, "Fix & ship");
    }

    /// The toolkit reads a click by its row in the menu it holds when the click comes; rows that
    /// did not move mean the same item in a menu the panel drew before a change.
    #[test]
    fn the_apps_own_rows_do_not_move_when_sessions_come_and_go() {
        let rows = |tabs: Vec<(u64, String)>| {
            let items = menu_items(&tray_menu::entries(tabs));
            // The toolkit's rows: one per item, plus one for each line.
            let mut rows = Vec::new();
            for item in items {
                if item.separator_before {
                    rows.push(None);
                }
                rows.push(Some(item.id));
            }
            rows
        };
        let none = rows(vec![]);
        let two = rows(vec![(2, "a".into()), (5, "b".into())]);
        let one = rows(vec![(5, "b".into())]);
        assert_eq!(&two[..3], &none[..], "New session, Open window and Quit keep rows 1-3");
        assert_eq!(&one[..3], &none[..]);
    }

    #[test]
    fn with_no_session_there_is_no_line_at_the_top() {
        let items = menu_items(&tray_menu::entries([]));
        assert!(items.iter().all(|i| !i.separator_before));
        assert_eq!(items.len(), 3);
    }

    #[test]
    fn a_tab_whose_id_does_not_fit_is_left_out_not_misnamed() {
        let items = menu_items(&tray_menu::entries([(u64::MAX, "huge".to_owned()), (3, "ok".to_owned())]));
        assert_eq!(
            items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            ["New session", "Open window", "Quit", "ok"]
        );
    }

    #[test]
    fn the_icon_is_the_arrows_in_white_on_transparency() {
        for size in [18, 36, TRAY_SIZE] {
            let icon = glyph(size).expect("the icon is drawn");
            assert_eq!((icon.width, icon.height), (size, size));
            let (pixels, _) = icon.rgba.as_chunks::<4>();
            // One colour: every pixel white, the shape in the alpha alone.
            assert!(pixels.iter().all(|p| p[..3] == [255, 255, 255]));
            let alpha = |x: u32, y: u32| pixels[(y * size + x) as usize][3];
            // The corners are clear (no square behind the arrows), and so is the edge.
            assert!((0..size).all(|i| [alpha(i, 0), alpha(i, size - 1), alpha(0, i), alpha(size - 1, i)] == [0; 4]));
            // Both arrows' shafts (units 4 to 6 and 10 to 12 down) are solid, and below the
            // lower shaft, right of its head, is clear.
            let at = |u: f32| ((u - VIEW.0) / VIEW.1 * size as f32) as u32;
            assert_eq!(alpha(at(6.), at(5.)), 255);
            assert_eq!(alpha(at(11.), at(13.)), 0);
            assert_eq!(alpha(at(12.), at(11.)), 255);
            // Smoothed edges: some pixels are partly covered.
            assert!(pixels.iter().any(|p| p[3] > 0 && p[3] < 255));
        }
    }

    #[test]
    fn a_failed_try_is_not_repeated_before_its_time_even_when_closing_asks() {
        let now = Instant::now();
        let mut tray = Tray {
            send: Some(Arc::new(|_| {})),
            failed_at: Some(now),
            notifier_failed_at: Some(now),
            ..Tray::default()
        };
        // Both just failed: neither the icon nor the server is asked again (no bus is touched,
        // or this would put an icon in the tray), not even by a forced sync.
        tray.sync(true, "tip".into(), true);
        assert_eq!(tray.failed_at, Some(now), "not tried again");
        assert!(tray.reach_notifier().is_none());
        assert_eq!(tray.notifier_failed_at, Some(now), "not tried again");
        assert!(!tray.enabled());
        assert!(!tray.notice("t", "x", Some(1)));
        assert!(!tray.usage_notice("Usage", "x"));
        tray.set_menu(tray_menu::entries([]));
        assert!(tray.menu.is_empty(), "no icon, so no copy of a menu it never got");
        assert!(tray.events().is_empty());
        // Turned off, the icon's failure is forgotten, so turning it on tries at once.
        tray.sync(false, String::new(), false);
        assert_eq!(tray.failed_at, None);
    }

    /// With no notification server, a notice falls back and is not sent again before [`RETRY`]:
    /// the toolkit asks the server again only when one is sent. Where a server answers (a
    /// desktop session), there is nothing to check.
    #[test]
    fn with_no_server_a_notice_falls_back_and_one_is_sent_again_after_a_while() {
        let identity = notify::Identity { name: NAME, app_id: APP_ID, icon: None };
        let Ok(notifier) = Notifier::new_background(&identity, || {}) else { return };
        let until = Instant::now() + Duration::from_secs(12);
        while notifier.availability() == notify::Availability::Unknown && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        if notifier.availability() != notify::Availability::Unavailable {
            return;
        }
        let mut tray = Tray { send: Some(Arc::new(|_| {})), notifier: Some(notifier), ..Tray::default() };
        assert!(!tray.notice("t", "x", Some(1)), "falls back");
        let sent = tray.sent_at.expect("the first is sent: the server may have come");
        assert!(!tray.usage_notice("Usage", "x"));
        assert_eq!(tray.sent_at, Some(sent), "not sent again so soon");
        tray.sent_at = Some(sent - RETRY);
        assert!(!tray.notice("t", "x", None));
        assert!(tray.sent_at.is_some_and(|at| at > sent), "sent again after a while");
    }

    #[test]
    fn not_attached_nothing_is_tried() {
        let mut tray = Tray::default();
        tray.sync(true, "tip".into(), true);
        assert!(!tray.enabled());
        assert!(!tray.notice("t", "x", Some(1)));
        assert!(!tray.usage_notice("Usage", "x"));
        tray.set_menu(tray_menu::entries([]));
        assert!(tray.menu.is_empty(), "no icon, so no copy of a menu it never got");
        assert!(tray.events().is_empty());
    }

    /// Run by hand on a desktop with a tray (`cargo test -p claude-switch live_ -- --ignored`).
    /// Nothing on the desktop is clicked: the test calls its own item over the bus, as the panel
    /// would, and reads what the panel's watcher has registered.
    #[test]
    #[ignore = "puts an icon in the desktop's tray and shows a notice for a moment"]
    fn live_icon_registers_serves_its_menu_and_hears_choices() {
        use std::process::Command;
        let busctl = |args: &[&str]| {
            let out = Command::new("busctl").arg("--user").args(args).output().expect("busctl");
            assert!(out.status.success(), "busctl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let registered = || {
            busctl(&[
                "get-property",
                "org.kde.StatusNotifierWatcher",
                "/StatusNotifierWatcher",
                "org.kde.StatusNotifierWatcher",
                "RegisteredStatusNotifierItems",
            ])
            .contains(&name)
        };
        let mut tray = Tray::default();
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = woken.clone();
        tray.send = Some(Arc::new(move |e| {
            assert_eq!(e, Event::Pending);
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        // The watcher answers on the tray's own thread; the app hears of it by a wake.
        let taken = |tray: &Tray| {
            let until = Instant::now() + Duration::from_secs(6);
            while !tray.enabled() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            tray.enabled()
        };
        tray.sync(true, "Claude Switch - test".into(), true);
        assert!(taken(&tray), "the icon was taken");
        tray.set_menu(tray_menu::entries([(7, "Fix & ship".to_owned())]));
        std::thread::sleep(Duration::from_millis(300));
        assert!(registered(), "the watcher lists the item");
        let tip = busctl(&["get-property", &name, "/StatusNotifierItem", "org.kde.StatusNotifierItem", "ToolTip"]);
        assert!(tip.contains("Claude Switch - test"), "{tip}");
        let layout =
            busctl(&["call", "--", &name, "/MenuBar", "com.canonical.dbusmenu", "GetLayout", "iias", "0", "-1", "0"]);
        // The panel's rows have ids of their own (New session, Open window and Quit are rows
        // 1-3, the line row 4, the tab row 5); the toolkit turns a row back into the item's id.
        for label in ["\"Fix & ship\"", "\"separator\"", "\"New session\"", "\"Open window\"", "\"Quit\""] {
            assert!(layout.contains(label), "{label} in {layout}");
        }
        // A choice and a click, as the panel sends them.
        busctl(&[
            "call",
            "--",
            &name,
            "/MenuBar",
            "com.canonical.dbusmenu",
            "Event",
            "isvu",
            "5",
            "clicked",
            "s",
            "",
            "0",
        ]);
        busctl(&["call", "--", &name, "/StatusNotifierItem", "org.kde.StatusNotifierItem", "Activate", "ii", "0", "0"]);
        std::thread::sleep(Duration::from_millis(200));
        assert!(woken.load(std::sync::atomic::Ordering::SeqCst) >= 3, "woken for the answer and both events");
        assert_eq!(tray.events(), [Event::Chosen(Choice::Tab(7)), Event::Open]);
        // Turned off and on again at once, the icon comes back (the bus name is let go).
        tray.sync(false, String::new(), false);
        assert!(!tray.enabled());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!registered(), "turned off, the item is gone");
        tray.sync(true, "Claude Switch - again".into(), false);
        assert!(taken(&tray), "taken again");
        // A notice through the notification server, closed again at once.
        let identity = notify::Identity { name: NAME, app_id: APP_ID, icon: None };
        tray.notifier = Some(Notifier::new_background(&identity, || {}).expect("a notifier"));
        assert!(tray.usage_notice("Claude Switch test", "Checking notices; this closes by itself."));
        std::thread::sleep(Duration::from_millis(500));
        tray.discard_usage_notices();
    }

    #[test]
    fn click_targets_are_kept_for_the_latest_notices_only() {
        let mut tray = Tray::default();
        for n in 0..(KEPT as u64 + 3) {
            tray.remember(notify::Id(n), Some(n));
        }
        assert_eq!(tray.notices.len(), KEPT);
        assert_eq!(tray.forget(notify::Id(0)), None, "the oldest were let go");
        assert_eq!(tray.forget(notify::Id(KEPT as u64 + 2)), Some(Some(KEPT as u64 + 2)));
        assert_eq!(tray.forget(notify::Id(KEPT as u64 + 2)), None, "forgotten once used");
    }

    #[test]
    fn a_usage_notice_taken_back_is_forgotten() {
        let mut tray = Tray { usage: Some(notify::Id(5)), ..Tray::default() };
        tray.remember(notify::Id(5), None);
        tray.remember(notify::Id(6), Some(2));
        tray.discard_usage_notices();
        assert_eq!(tray.usage, None);
        assert_eq!(tray.notices.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [notify::Id(6)]);
    }
}
