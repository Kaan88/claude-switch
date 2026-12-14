//! Native notification-area integration. No installer, shortcut, COM activator or external process.
//!
//! `Shell_NotifyIconW` sends a synchronous message to Explorer's taskbar window and can hang when
//! Explorer is wedged. Window subclassing and popup menus stay on the owning window thread as
//! Windows requires; every `Shell_NotifyIconW` call runs in FIFO order on a dedicated worker
//! thread and wakes the window with [`Event::Pending`] when state changes.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::{Shell::*, WindowsAndMessaging::*};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

const CALLBACK: u32 = WM_APP + 71;
const SUBCLASS: usize = 71;
const ICON: u32 = 1;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1; // SDK: NIN_SELECT | NINF_KEY

pub use crate::tray_menu::Event;

type NotifyFn = fn(u32, &NOTIFYICONDATAW) -> i32;
type SendEvent = Arc<dyn Fn(Event) + Send + Sync>;

struct SubclassEntry {
    restart: u32,
    send: SendEvent,
    worker: Option<Sender<TrayOp>>,
}

thread_local! {
    static CALLBACKS: RefCell<HashMap<usize, SubclassEntry>> = RefCell::default();
}

/// Privately owned `HICON` shared with the tray worker so `DestroyIcon` runs only after both the
/// window and any in-flight `Shell_NotifyIconW` call are done with it.
struct OwnedIcon(isize);

impl OwnedIcon {
    fn raw(&self) -> HICON {
        self.0 as HICON
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: privately owned icon created by CreateIconFromResourceEx; no thread holds a
            // reference to it anymore.
            unsafe { DestroyIcon(self.0 as HICON) };
        }
    }
}

enum TrayOp {
    Sync { generation: u64, hwnd: usize, icon: Arc<OwnedIcon>, tip: String, was_added: bool },
    Delete { hwnd: usize },
    Balloon { generation: u64, hwnd: usize, title: String, text: String },
}

#[derive(Debug, PartialEq, Eq)]
enum TrayResult {
    Synced { generation: u64, added: bool },
    BalloonFailed { generation: u64 },
}

fn real_notify_icon(message: u32, data: &NOTIFYICONDATAW) -> i32 {
    // SAFETY: callers build a matching cbSize and NUL-terminated fixed buffers in `data`.
    unsafe { Shell_NotifyIconW(message, data) }
}

fn data_for(hwnd: usize) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd as HWND, uID: ICON, ..Default::default() }
}

fn spawn_worker(notify: NotifyFn, wake: Option<SendEvent>) -> Option<(Sender<TrayOp>, Receiver<TrayResult>)> {
    let (op_tx, op_rx) = mpsc::channel::<TrayOp>();
    let (res_tx, res_rx) = mpsc::channel::<TrayResult>();
    std::thread::Builder::new()
        .name("tray-shell".into())
        .spawn(move || {
            let mut added_on_worker = false;
            while let Ok(op) = op_rx.recv() {
                match op {
                    TrayOp::Sync { generation, hwnd, icon, tip, was_added } => {
                        let mut data = data_for(hwnd);
                        data.uFlags = NIF_TIP | NIF_SHOWTIP;
                        fill(&mut data.szTip, &tip);
                        let mut added = false;
                        if (was_added || added_on_worker) && notify(NIM_MODIFY, &data) != 0 {
                            added = true;
                        } else {
                            data.uFlags |= NIF_MESSAGE | NIF_ICON;
                            data.uCallbackMessage = CALLBACK;
                            data.hIcon = icon.raw();
                            if notify(NIM_ADD, &data) != 0 {
                                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                                added = notify(NIM_SETVERSION, &data) != 0;
                                if !added {
                                    notify(NIM_DELETE, &data);
                                }
                            }
                        }
                        added_on_worker = added;
                        if res_tx.send(TrayResult::Synced { generation, added }).is_ok()
                            && let Some(wake) = &wake
                        {
                            wake(Event::Pending);
                        }
                    }
                    TrayOp::Delete { hwnd } => {
                        notify(NIM_DELETE, &data_for(hwnd));
                        added_on_worker = false;
                    }
                    TrayOp::Balloon { generation, hwnd, title, text } => {
                        let mut data = data_for(hwnd);
                        data.uFlags = NIF_INFO;
                        data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
                        fill(&mut data.szInfoTitle, &title);
                        fill(&mut data.szInfo, &text);
                        if notify(NIM_MODIFY, &data) == 0
                            && res_tx.send(TrayResult::BalloonFailed { generation }).is_ok()
                            && let Some(wake) = &wake
                        {
                            wake(Event::Pending);
                        }
                    }
                }
            }
        })
        .ok()?;
    Some((op_tx, res_rx))
}

struct Balloon {
    title: String,
    text: String,
    tab: Option<u64>,
    /// A usage warning, which the app may take back; named by this, not by its title, because a
    /// title can be a session's name (2026-12-01 review).
    usage: bool,
}

/// How long a balloon may stay "shown" with no word from Windows. A balloon Windows drops (quiet
/// time, Do not disturb) may send none of the three messages that end one; without this the first
/// such balloon would hold every later notice back for the rest of the run.
const BALLOON_STUCK: Duration = Duration::from_secs(30);

pub struct Tray {
    hwnd: HWND,
    icon: Option<Arc<OwnedIcon>>,
    added: bool,
    sync_in_flight: bool,
    generation: u64,
    requested_tip: Option<String>,
    queue: VecDeque<Balloon>,
    active: Option<Balloon>,
    shown_at: Option<Instant>,
    worker: Option<Sender<TrayOp>>,
    results: Option<Receiver<TrayResult>>,
    wake: Option<SendEvent>,
    notify: NotifyFn,
}

impl Default for Tray {
    fn default() -> Self {
        Self {
            hwnd: std::ptr::null_mut(),
            icon: None,
            added: false,
            sync_in_flight: false,
            generation: 0,
            requested_tip: None,
            queue: VecDeque::new(),
            active: None,
            shown_at: None,
            worker: None,
            results: None,
            wake: None,
            notify: real_notify_icon,
        }
    }
}

impl Tray {
    pub fn attach(&mut self, window: &Window, send: impl Fn(Event) + Send + Sync + 'static) {
        let Some(hwnd) = hwnd(window) else { return };
        if !self.hwnd.is_null() {
            return;
        }
        let send: SendEvent = Arc::new(send);
        let worker = self.ensure_worker(Some(Arc::clone(&send)));
        // SAFETY: HWND belongs to this UI thread; the callback and registered name have static lifetime.
        unsafe {
            let restart = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            if restart == 0 || SetWindowSubclass(hwnd, Some(subclass), SUBCLASS, 0) == 0 {
                return;
            }
            CALLBACKS.with(|callbacks| {
                callbacks
                    .borrow_mut()
                    .insert(hwnd as usize, SubclassEntry { restart, send: Arc::clone(&send), worker });
            });
            self.hwnd = hwnd;
            self.wake = Some(send);
            self.icon = Some(Arc::new(OwnedIcon(app_icon() as isize)));
        }
    }

    fn ensure_worker(&mut self, wake: Option<SendEvent>) -> Option<Sender<TrayOp>> {
        if let Some(tx) = &self.worker {
            return Some(tx.clone());
        }
        let (tx, rx) = spawn_worker(self.notify, wake)?;
        self.worker = Some(tx.clone());
        self.results = Some(rx);
        Some(tx)
    }

    pub fn enabled(&self) -> bool {
        self.added
    }

    /// True while the initial registration is waiting for Explorer on the worker thread.
    pub fn pending(&self) -> bool {
        self.sync_in_flight && !self.added
    }

    fn needs_sync(&self, tip: &str, force: bool) -> bool {
        force || self.requested_tip.as_deref() != Some(tip)
    }

    pub fn sync(&mut self, enabled: bool, tip: String, force: bool) {
        if self.hwnd.is_null() {
            return;
        }
        self.drain_results();
        self.show_waiting();
        if !enabled {
            self.remove_icon();
            self.requested_tip = None;
            return;
        }
        if !self.needs_sync(&tip, force) {
            return;
        }
        let Some(icon) = self.icon.clone() else { return };
        let Some(tx) = self.ensure_worker(self.wake.clone()) else {
            self.requested_tip = Some(tip);
            return;
        };
        let generation = self.generation;
        if tx
            .send(TrayOp::Sync { generation, hwnd: self.hwnd as usize, icon, tip: tip.clone(), was_added: self.added })
            .is_ok()
        {
            self.sync_in_flight = true;
        }
        // Even a failed registration must not retry on every terminal wake.
        self.requested_tip = Some(tip);
    }

    pub fn explorer_restarted(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.added = false;
        self.sync_in_flight = false;
        self.requested_tip = None;
        self.queue.clear();
        self.active = None;
        self.shown_at = None;
    }

    fn remove_icon(&mut self) {
        if self.added || self.sync_in_flight {
            if let Some(tx) = &self.worker {
                let _ = tx.send(TrayOp::Delete { hwnd: self.hwnd as usize });
            }
            self.explorer_restarted();
        }
    }

    /// Keep the click destination paired with the one balloon handed to the shell.
    pub fn notice(&mut self, title: &str, text: &str, tab: Option<u64>) -> bool {
        self.enqueue(Balloon { title: title.into(), text: text.into(), tab, usage: false })
    }

    /// A usage warning: the same, but `discard_usage_notices` can take it back.
    pub fn usage_notice(&mut self, title: &str, text: &str) -> bool {
        self.enqueue(Balloon { title: title.into(), text: text.into(), tab: None, usage: true })
    }

    /// True when the balloon is shown or waits its turn, false when it was refused or lost.
    fn enqueue(&mut self, balloon: Balloon) -> bool {
        if !self.added || self.queue.len() >= 16 {
            return false;
        }
        self.expire_stuck(Instant::now());
        self.queue.push_back(balloon);
        self.next_balloon();
        self.active.is_some() || !self.queue.is_empty()
    }

    /// Called on every attention tick: lets go of a stuck balloon and shows the next one waiting, so a
    /// notice queued behind it does not wait for a third notice to arrive.
    fn show_waiting(&mut self) {
        if !self.added || (self.active.is_none() && self.queue.is_empty()) {
            return;
        }
        self.expire_stuck(Instant::now());
        self.next_balloon();
    }

    /// When a shown balloon with others queued behind it is let go of as stuck: the app wakes then,
    /// so the queued notice does not wait for the next event in an idle window (round 2, R2-N1).
    pub fn stuck_wake(&self) -> Option<Instant> {
        let waiting = self.added && self.active.is_some() && !self.queue.is_empty();
        self.shown_at.filter(|_| waiting).map(|at| at + BALLOON_STUCK)
    }

    /// Lets go of a balloon Windows never ended.
    fn expire_stuck(&mut self, now: Instant) {
        if self.active.is_some() && self.shown_at.is_some_and(|at| now.duration_since(at) >= BALLOON_STUCK) {
            self.active = None;
            self.shown_at = None;
        }
    }

    pub fn discard_usage_notices(&mut self) {
        self.queue.retain(|balloon| !balloon.usage);
    }

    fn next_balloon(&mut self) {
        if self.active.is_some() {
            return;
        }
        while let Some(balloon) = self.queue.pop_front() {
            let Some(tx) = &self.worker else {
                continue;
            };
            if tx
                .send(TrayOp::Balloon {
                    generation: self.generation,
                    hwnd: self.hwnd as usize,
                    title: balloon.title.clone(),
                    text: balloon.text.clone(),
                })
                .is_ok()
            {
                self.active = Some(balloon);
                self.shown_at = Some(Instant::now());
                break;
            }
        }
    }

    pub fn balloon_done(&mut self) -> Option<Option<u64>> {
        let target = self.active.take().map(|balloon| balloon.tab);
        self.shown_at = None;
        self.next_balloon();
        target
    }

    /// The menu is built when it is opened ([`Tray::menu`]); nothing is kept.
    pub fn set_menu(&mut self, _entries: Vec<(crate::tray_menu::Choice, String)>) {}

    /// Drains worker completions reported via [`Event::Pending`].
    pub fn events(&mut self) -> Vec<Event> {
        self.drain_results();
        Vec::new()
    }

    fn drain_results(&mut self) {
        let Some(rx) = &self.results else { return };
        let mut received = Vec::new();
        while let Ok(res) = rx.try_recv() {
            received.push(res);
        }
        for res in received {
            match res {
                TrayResult::Synced { generation, added } if generation == self.generation => {
                    self.sync_in_flight = false;
                    self.added = added;
                    if added {
                        self.next_balloon();
                    }
                }
                TrayResult::BalloonFailed { generation } if generation == self.generation => {
                    self.active = None;
                    self.shown_at = None;
                    self.next_balloon();
                }
                TrayResult::Synced { .. } | TrayResult::BalloonFailed { .. } => {}
            }
        }
    }

    pub fn menu(&self, at: Option<(i32, i32)>, labels: &[String]) -> Option<usize> {
        if !self.added {
            return None;
        }
        let mut point = POINT::default();
        // SAFETY: the menu is created, used and destroyed on the owning window thread; AppendMenu
        // copies each label and TrackPopupMenu returns a command rather than calling app handlers.
        unsafe {
            if let Some((x, y)) = at {
                point = POINT { x, y };
            } else if GetCursorPos(&mut point) == 0 {
                return None;
            }
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
            }
            for (i, label) in labels.iter().enumerate() {
                let wide = wide(&label.replace('&', "&&"));
                AppendMenuW(menu, MF_STRING, i + 1, wide.as_ptr());
            }
            SetForegroundWindow(self.hwnd);
            let choice = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                self.hwnd,
                std::ptr::null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            usize::try_from(choice).ok()?.checked_sub(1)
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let bound = CALLBACKS.with(|callbacks| callbacks.borrow_mut().remove(&(self.hwnd as usize)).is_some());
        if bound {
            self.remove_icon();
        }
        // SAFETY: the binding was for a still-live window on this thread. `OwnedIcon` drops the
        // icon once the worker thread has also let go of it.
        unsafe {
            if bound {
                RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS);
            }
        }
    }
}

// SAFETY: Comctl32 calls this only for the HWND and owning thread registered in `attach`.
unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        let removed = CALLBACKS.with(|callbacks| callbacks.borrow_mut().remove(&(hwnd as usize)));
        if let Some(entry) = removed
            && let Some(worker) = entry.worker
        {
            let _ = worker.send(TrayOp::Delete { hwnd: hwnd as usize });
        }
        // SAFETY: this callback is on the window thread, during destruction of this very window.
        unsafe {
            RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS);
        }
    } else {
        CALLBACKS.with(|callbacks| {
            let callbacks = callbacks.borrow();
            let Some(entry) = callbacks.get(&(hwnd as usize)) else { return };
            let restart = entry.restart;
            let event = if message == restart && restart != 0 {
                Some(Event::ExplorerRestarted)
            } else if message == CALLBACK && (lparam as u32 >> 16) == ICON {
                match lparam as u32 & 0xffff {
                    WM_CONTEXTMENU => {
                        let point = (wparam as i16 as i32, (wparam >> 16) as i16 as i32);
                        Some(Event::Menu((point != (-1, -1)).then_some(point)))
                    }
                    NIN_SELECT | NIN_KEYSELECT => Some(Event::Open),
                    NIN_BALLOONUSERCLICK => Some(Event::BalloonClick),
                    NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => Some(Event::BalloonDone),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(event) = event {
                (entry.send)(event);
            }
        });
    }
    // SAFETY: forward the untouched message to the next handler in this subclass chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn wide(text: &str) -> Vec<u16> {
    text.chars().filter(|&c| c != '\0').collect::<String>().encode_utf16().chain([0]).collect()
}

fn fill(buffer: &mut [u16], text: &str) {
    let mut index = 0;
    for ch in text.chars().filter(|&c| c != '\0') {
        let end = index + ch.len_utf16();
        if end >= buffer.len() {
            break;
        }
        ch.encode_utf16(&mut buffer[index..end]);
        index = end;
    }
    buffer[index] = 0;
}

fn hwnd(window: &Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

fn app_icon() -> HICON {
    // This committed ICO starts with a 16×16 RT_ICON image (the third and fourth directory
    // DWORDs give its length and offset). Only the image, not the ICO directory, goes to User32.
    let ico = include_bytes!("../../../assets/icon.ico");
    let size = u32::from_le_bytes(ico[14..18].try_into().unwrap());
    let offset = u32::from_le_bytes(ico[18..22].try_into().unwrap()) as usize;
    let image = ico[offset..offset + size as usize].to_vec();
    // SAFETY: image points at a live, complete icon resource from a bundled, trusted ICO.
    unsafe { CreateIconFromResourceEx(image.as_ptr(), size, 1, 0x0003_0000, 0, 0, LR_DEFAULTCOLOR) }
}

pub fn flash(window: &Window) {
    if let Some(hwnd) = hwnd(window) {
        let data =
            FLASHWINFO { cbSize: size_of::<FLASHWINFO>() as u32, hwnd, dwFlags: FLASHW_TRAY, uCount: 1, dwTimeout: 0 };
        // SAFETY: hwnd is the live app window and data lives through the call.
        unsafe { FlashWindowEx(&data) };
    }
}

/// Whether [`flash`] shows anything: the taskbar button always flashes on Windows.
pub fn flash_signals(_window: &Window) -> bool {
    true
}

/// Takes the window off the screen for close to tray; true when it is hidden.
pub fn hide(window: &Window) -> bool {
    window.set_visible(false);
    true
}

pub fn show(window: &Window) {
    window.set_visible(true);
    if window.is_minimized() == Some(true) {
        window.set_minimized(false);
    }
    window.focus_window();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_queued_usage_preserves_waiting_tab_balloons() {
        let mut tray = Tray::default();
        tray.queue.push_back(Balloon { title: "Usage".into(), text: "usage".into(), tab: None, usage: true });
        // A session named "Usage" is still a session's balloon.
        tray.queue.push_back(Balloon { title: "Usage".into(), text: "waiting".into(), tab: Some(8), usage: false });
        tray.queue.push_back(Balloon {
            title: "Session waiting".into(),
            text: "waiting".into(),
            tab: Some(9),
            usage: false,
        });
        tray.discard_usage_notices();
        assert_eq!(tray.queue.iter().map(|balloon| balloon.tab).collect::<Vec<_>>(), [Some(8), Some(9)]);
    }

    #[test]
    fn a_waiting_notice_is_shown_without_a_third_one_arriving() {
        let mut tray = Tray::default();
        tray.added = true;
        let start = Instant::now() - BALLOON_STUCK;
        tray.active = Some(Balloon { title: "t".into(), text: "x".into(), tab: Some(1), usage: false });
        tray.shown_at = Some(start);
        tray.queue.push_back(Balloon { title: "t".into(), text: "y".into(), tab: Some(2), usage: false });
        tray.show_waiting();
        // No window here, so Windows refuses the next balloon; what counts is that the stuck one was
        // let go and the queue was taken up by the tick alone.
        assert!(tray.queue.is_empty());
    }

    #[test]
    fn a_notice_queued_behind_a_balloon_wakes_the_app_when_that_one_counts_as_stuck() {
        let mut tray = Tray::default();
        tray.added = true;
        let start = Instant::now();
        tray.active = Some(Balloon { title: "t".into(), text: "x".into(), tab: Some(1), usage: false });
        tray.shown_at = Some(start);
        assert_eq!(tray.stuck_wake(), None, "nothing waits");
        tray.queue.push_back(Balloon { title: "t".into(), text: "y".into(), tab: Some(2), usage: false });
        assert_eq!(tray.stuck_wake(), Some(start + BALLOON_STUCK));
    }

    #[test]
    fn a_balloon_windows_never_ended_is_let_go_after_a_while() {
        let mut tray = Tray::default();
        let start = Instant::now();
        tray.active = Some(Balloon { title: "t".into(), text: "x".into(), tab: Some(1), usage: false });
        tray.shown_at = Some(start);
        tray.expire_stuck(start + Duration::from_secs(5));
        assert!(tray.active.is_some(), "a balloon on screen is kept");
        tray.expire_stuck(start + BALLOON_STUCK);
        assert!(tray.active.is_none(), "one Windows dropped must not hold every later notice");
    }

    #[test]
    fn fixed_shell_buffers_keep_terminators_and_whole_surrogates() {
        let mut buffer = [0; 4];
        fill(&mut buffer, "a🌟z");
        assert_eq!(String::from_utf16(&buffer[..3]).unwrap(), "a🌟");
        assert_eq!(buffer[3], 0);
        let mut buffer = [0; 3];
        fill(&mut buffer, "a🌟");
        assert_eq!(buffer, [b'a' as u16, 0, 0]);
    }

    #[test]
    fn unchanged_tray_tip_skips_shell_until_restart_or_forced_sync() {
        let mut tray = Tray::default();
        tray.requested_tip.replace("same".into());
        assert!(!tray.needs_sync("same", false), "including after failed registration");
        assert!(tray.needs_sync("changed", false));
        assert!(tray.needs_sync("same", true), "before hiding the window");
        tray.explorer_restarted();
        assert!(tray.needs_sync("same", false));
    }

    #[test]
    fn a_blocked_shell_notify_never_blocks_sync_keeps_fifo_order_and_wakes_on_completion() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};

        static BLOCK: AtomicBool = AtomicBool::new(true);
        static OPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

        fn fake_notify(message: u32, _: &NOTIFYICONDATAW) -> i32 {
            while BLOCK.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            OPS.lock().unwrap().push(message);
            1
        }

        OPS.lock().unwrap().clear();
        BLOCK.store(true, Ordering::SeqCst);

        let woke = Arc::new(AtomicBool::new(false));
        let w = woke.clone();
        let mut tray = Tray::default();
        tray.hwnd = 1usize as HWND;
        tray.icon = Some(Arc::new(OwnedIcon(0)));
        tray.notify = fake_notify;
        tray.wake = Some(Arc::new(move |ev| {
            if ev == Event::Pending {
                w.store(true, Ordering::SeqCst);
            }
        }));

        let start = Instant::now();
        tray.sync(true, "tip 1".into(), false);
        assert!(start.elapsed() < Duration::from_secs(2), "sync returns without waiting for Explorer");
        assert!(tray.pending(), "pending while initial NIM_ADD is in flight");
        assert!(!tray.enabled());

        BLOCK.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !woke.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "worker woke the window");
            std::thread::sleep(Duration::from_millis(2));
        }
        tray.events();
        assert!(tray.enabled());
        assert!(!tray.pending());
        assert_eq!(*OPS.lock().unwrap(), vec![NIM_ADD, NIM_SETVERSION]);

        woke.store(false, Ordering::SeqCst);
        tray.sync(true, "tip 2".into(), false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !woke.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        tray.events();
        assert_eq!(*OPS.lock().unwrap(), vec![NIM_ADD, NIM_SETVERSION, NIM_MODIFY]);

        tray.sync(false, String::new(), false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while OPS.lock().unwrap().len() < 4 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(*OPS.lock().unwrap(), vec![NIM_ADD, NIM_SETVERSION, NIM_MODIFY, NIM_DELETE]);
        assert!(!tray.enabled());
    }

    #[test]
    fn stale_worker_results_from_before_explorer_restart_are_ignored() {
        let mut tray = Tray::default();
        let (tx, rx) = mpsc::channel();
        tray.results = Some(rx);
        tray.sync_in_flight = true;
        tx.send(TrayResult::Synced { generation: tray.generation, added: true }).unwrap();
        tray.explorer_restarted();
        tray.events();
        assert!(!tray.enabled(), "stale Synced from before restart must not mark tray enabled");
    }
}
