//! A temporary Windows clipboard lease for Alt+V. Do not overwrite another application's copy.

mod formats;

use std::cell::RefCell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HWND, WAIT_TIMEOUT};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowThreadProcessId, HWND_MESSAGE,
};
use windows_sys::w;

use super::{
    Backup, DRAFT_SIZE, Format, LoadingPicture, MAX_DIM, MAX_PICTURE_BYTES, PICTURE_DIMENSIONS, PICTURE_SIZE, Picture,
    RestorePoll, RestoreReport, ShowError, StartError, budget, dib, dib_size, png_dimensions, png_into_dib,
    png_thumbnail, smaller_png, valid_dimensions,
    worker::{Lane, Task},
};
use formats::{Entry, PreparedBlock};

const BITMAP: u32 = 2;
const UNICODE_TEXT: u32 = 13; // CF_UNICODETEXT
const DIB: u32 = 8;
const DIB_V5: u32 = 17;

const WRITE: &str = "Chat couldn’t put the picture on the clipboard.";
const CHANGED: &str = "The clipboard changed while staging pictures. Check the terminal. Draft kept.";
const MAX_BACKUP_BYTES: usize = 192 * 1024 * 1024;
const RETRY_INTERVAL: Duration = Duration::from_millis(50);
const RESTORE_LIMIT: Duration = Duration::from_secs(2);
static STAGING: AtomicBool = AtomicBool::new(false);
thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

struct Permit;

impl Drop for Permit {
    fn drop(&mut self) {
        STAGING.store(false, Ordering::Release);
    }
}

struct Owner(HWND);

impl Owner {
    fn new() -> Result<Self, &'static str> {
        // SAFETY: STATIC is a system class. Use a message-only window as the clipboard owner;
        // OpenClipboard(NULL) cannot be followed by both EmptyClipboard and SetClipboardData.
        let hwnd = unsafe {
            CreateWindowExW(0, w!("STATIC"), w!(""), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null_mut())
        };
        if hwnd.is_null() { Err(WRITE) } else { Ok(Self(hwnd)) }
    }

    fn owns(&self, marker: u32) -> bool {
        // SAFETY: These queries take no pointer and need no open clipboard. Check ownership
        // again after the format lookup, or hold `Open` for the authoritative check before writing.
        // Windows may materialize a requested synthesized format and bump the clipboard sequence
        // without changing the owner or the private marker. Do not compare sequences.
        unsafe {
            is_ours(self.0, GetClipboardOwner(), || IsClipboardFormatAvailable(marker) != 0, || GetClipboardOwner())
        }
    }
}

fn is_ours<T: Copy + Eq>(ours: T, first: T, marker: impl FnOnce() -> bool, current: impl FnOnce() -> T) -> bool {
    first == ours && marker() && current() == ours
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: Our window belongs to this thread and no formats use delayed rendering.
        unsafe { DestroyWindow(self.0) };
    }
}

struct Open;

enum ReadError {
    Unavailable,
    TooLarge,
    PngDimensions,
    DraftFull,
    AppFull,
}

impl Open {
    fn new(owner: Option<&Owner>) -> Result<Self, &'static str> {
        let hwnd = owner.map_or(null_mut(), |o| o.0);
        // SAFETY: `hwnd` is either null for reading or our live, thread-local window.
        if unsafe { OpenClipboard(hwnd) } == 0 { Err(super::BUSY) } else { Ok(Self) }
    }

    fn html(&self) -> Option<Vec<u8>> {
        // SAFETY: The format name is NUL-terminated and this guard holds the clipboard open.
        let id = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
        if !self.available(id) {
            return None;
        }
        let handle = unsafe { GetClipboardData(id) };
        if handle.is_null() {
            return None;
        }
        formats::with_global(handle, |ptr| {
            // SAFETY: The block is locked for the duration of this closure.
            let size = unsafe { GlobalSize(handle) }.min(mdshared_ui::cf_html::MAX_BYTES + 1);
            let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) };
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            (end <= mdshared_ui::cf_html::MAX_BYTES).then(|| bytes[..end].to_vec())
        })
        .flatten()
    }

    fn available(&self, id: u32) -> bool {
        // SAFETY: No pointers; the caller holds the open clipboard.
        id != 0 && unsafe { IsClipboardFormatAvailable(id) } != 0
    }

    fn staged_picture(&self, markers: StagingMarkers) -> bool {
        // SAFETY: The clipboard stays open while reading the owner and both marker formats.
        let owner = unsafe { GetClipboardOwner() };
        markers.staged_by(
            owner as usize as u64,
            |format| self.available(format),
            |format, expected| self.marker_matches(format, expected),
            || live_switch_owner(owner),
        )
    }

    fn marker_matches(&self, marker: u32, expected: &[u8]) -> bool {
        // SAFETY: Both marker formats contain HGLOBAL data. The clipboard is open and
        // the slice stays within the allocation and is used only while the block is locked.
        unsafe {
            let data = GetClipboardData(marker);
            if data.is_null() || GlobalSize(data) < expected.len() {
                return false;
            }
            formats::with_global(data, |ptr| std::slice::from_raw_parts(ptr.cast::<u8>(), expected.len()) == expected)
                .unwrap_or(false)
        }
    }

    fn read(&self, id: u32, room: usize) -> Result<Format, ReadError> {
        // SAFETY: Only HGLOBAL formats reach this method. This guard keeps the clipboard open;
        // the OS owns the handle, so lock it only long enough to copy its bounded contents.
        unsafe {
            let handle = GetClipboardData(id);
            let size = if handle.is_null() { 0 } else { GlobalSize(handle) };
            if size > MAX_PICTURE_BYTES {
                return Err(ReadError::TooLarge);
            }
            if size > room {
                return Err(ReadError::DraftFull);
            }
            if size == 0 {
                return Err(ReadError::Unavailable);
            }
            let charge = budget::DRAFT_PICTURES.reserve(size).ok_or(ReadError::AppFull)?;
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return Err(ReadError::Unavailable);
            }
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size).into();
            GlobalUnlock(handle);
            Ok(Format { id, bytes, charge: Some(charge) })
        }
    }

    fn save(&self) -> Backup<Entry> {
        let mut saved = Backup::new();
        let mut left = MAX_BACKUP_BYTES;
        let mut id = 0;
        let mut bitmap = false;
        loop {
            // SAFETY: Enumeration and its error check are on the same thread with the clipboard open.
            id = unsafe { EnumClipboardFormats(id) };
            if id == 0 {
                if unsafe { GetLastError() } != 0 {
                    saved.incomplete = true;
                }
                break;
            }
            if id == BITMAP {
                // Windows also exposes this non-HGLOBAL format as a DIB. Restoring that DIB
                // lets Windows synthesize the bitmap handle again.
                bitmap = true;
                continue;
            }
            if saved.entries.len() == 64 {
                saved.incomplete = true;
                break;
            }
            // SAFETY: The clipboard is open and the handle is borrowed until it closes.
            saved.keep(Entry::duplicate(id, unsafe { GetClipboardData(id) }, left).map(|(entry, size)| {
                left -= size;
                entry
            }));
        }
        if bitmap && !saved.entries.iter().any(|f| matches!(f.id, DIB | DIB_V5)) {
            let copy = if saved.entries.len() < 64 {
                Entry::duplicate(DIB, unsafe { GetClipboardData(DIB) }, left).map(|(entry, _)| entry)
            } else {
                None
            };
            saved.keep(copy);
        }
        saved
    }

    fn empty(&self) -> bool {
        // SAFETY: The clipboard is open on this thread with our live owner window.
        unsafe { EmptyClipboard() != 0 }
    }

    fn publish(&self, entries: &mut [Entry]) -> bool {
        // Try every format even if one fails, so formats that can be put back are not lost.
        entries.iter_mut().fold(true, |all, entry| entry.publish() & all)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: Guard for a successful OpenClipboard on this thread.
        unsafe { CloseClipboard() };
    }
}

/// Takes text and its optional HTML from the same clipboard open.
pub(in crate::view::chat) fn text(read_html: bool) -> Result<Option<String>, &'static str> {
    let open = Open::new(None)?;
    // SAFETY: The clipboard is open on this thread. The OS owns the text handle.
    let handle = unsafe { GetClipboardData(UNICODE_TEXT) };
    if handle.is_null() {
        return Ok(None);
    }
    let text = formats::with_global(handle, |ptr| {
        // SAFETY: The locked clipboard block contains up to this many UTF-16 code units.
        let count = unsafe { GlobalSize(handle) } / size_of::<u16>();
        let units = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), count) };
        decode_text(units)
    })
    .filter(|text| !text.is_empty());
    let Some(text) = text else { return Ok(None) };
    Ok(Some(super::super::rich_paste::pasted(text, move || {
        let html = if read_html { open.html() } else { None };
        drop(open);
        mdshared_ui::cf_html::fragment(&html?)
    })))
}

#[derive(Clone, Copy)]
struct StagingMarkers {
    current: u32,
    legacy: u32,
}

impl StagingMarkers {
    fn register() -> Option<Self> {
        // SAFETY: The format names are static and NUL terminated.
        let (current, legacy) = unsafe {
            (
                RegisterClipboardFormatW(w!("ClaudeSwitch.PictureStaging.2")),
                RegisterClipboardFormatW(w!("ClaudeSwitch.PictureStaging.1")),
            )
        };
        (current != 0 && legacy != 0).then_some(Self { current, legacy })
    }

    fn payloads(self, owner: &[u8; 8]) -> [(u32, &[u8]); 2] {
        [(self.current, owner), (self.legacy, &[1])]
    }

    fn staged_by(
        self,
        owner: u64,
        available: impl Fn(u32) -> bool,
        matches: impl FnOnce(u32, &[u8]) -> bool,
        legacy_owner: impl FnOnce() -> bool,
    ) -> bool {
        if owner == 0 {
            return false;
        }
        if available(self.current) {
            matches(self.current, &owner.to_le_bytes())
        } else {
            available(self.legacy) && matches(self.legacy, &[1]) && legacy_owner()
        }
    }
}

/// Legacy markers identify a staged picture only when the owner is a running Switch executable.
fn live_switch_owner(owner: HWND) -> bool {
    // SAFETY: The window handle is queried without dereferencing it. All output storage is
    // initialized, and the query-only process handle is closed after a nonblocking liveness check.
    unsafe {
        let mut pid = 0;
        if GetWindowThreadProcessId(owner, &mut pid) == 0 {
            return false;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut path = vec![0u16; 32_768];
        let mut len = path.len() as u32;
        let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) != 0;
        let mut current = 0;
        let live = named
            && GetWindowThreadProcessId(owner, &mut current) != 0
            && current == pid
            && WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        live && switch_image(&path[..len as usize])
    }
}

fn switch_image(path: &[u16]) -> bool {
    let name = path.rsplit(|&unit| unit == u16::from(b'\\') || unit == u16::from(b'/')).next().unwrap_or_default();
    String::from_utf16_lossy(name).eq_ignore_ascii_case("claude-switch.exe")
}

/// Publishes the original line endings to CF_UNICODETEXT with one attempt to open the clipboard.
pub(crate) fn copy_text(text: &str) -> Result<(), &'static str> {
    let mut entry = Entry::bytes(UNICODE_TEXT, &encode_text(text)).ok_or(super::COPY_FAILED)?;
    let owner = Owner::new()?;
    let markers = StagingMarkers::register().ok_or(super::COPY_FAILED)?;
    let open = Open::new(Some(&owner))?;
    copy_if_unstaged(open.staged_picture(markers), || open.empty() && entry.publish())
}

fn copy_if_unstaged(staged: bool, publish: impl FnOnce() -> bool) -> Result<(), &'static str> {
    if staged {
        return Err(super::BUSY);
    }
    publish().then_some(()).ok_or(super::COPY_FAILED)
}

fn encode_text(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn decode_text(units: &[u16]) -> String {
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

pub(in crate::view::chat) fn picture(
    room: usize,
    wake: Option<crate::view::Wake>,
) -> Result<Option<LoadingPicture>, &'static str> {
    if STAGING.load(Ordering::Acquire) {
        return Err(super::BUSY);
    }
    // SAFETY: The registered name is static and NUL terminated.
    let png_id = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    let open = Open::new(None)?;
    let selected =
        preferred_picture(png_id, open.available(BITMAP), |id| open.available(id).then(|| open.read(id, room)))?;
    drop(open);
    let Some(format) = selected else { return Ok(None) };
    Ok(Some(start_preview(format, png_id, wake)?))
}

fn start_preview(
    mut format: Format,
    png_id: u32,
    wake: Option<crate::view::Wake>,
) -> Result<LoadingPicture, &'static str> {
    let bytes = format.bytes.len();
    let task = Task::start(Lane::Preview, wake, move || {
        let thumbnail = if format.id == png_id {
            Some(png_thumbnail(&format.bytes).ok_or("Chat couldn’t decode the clipboard PNG.")?)
        } else if let Some(dib) = dib(&format.bytes) {
            let thumbnail = dib.thumbnail();
            if png_id != 0
                && let Some(bytes) = smaller_png(&dib, format.bytes.len())
            {
                format.id = png_id;
                format.bytes = bytes.into_boxed_slice();
                if let Some(charge) = &mut format.charge {
                    charge.shrink(format.bytes.len());
                }
            }
            thumbnail
        } else {
            None
        };
        Ok(Picture { format: std::sync::Arc::new(format), thumbnail })
    })?;
    Ok(LoadingPicture { bytes, task })
}

fn preferred_picture(
    png_id: u32,
    mut has_picture: bool,
    mut read: impl FnMut(u32) -> Option<Result<Format, ReadError>>,
) -> Result<Option<Format>, &'static str> {
    let mut too_large = false;
    let mut too_wide = false;
    let mut draft_full = false;
    let mut app_full = false;
    for id in [png_id, DIB_V5, DIB].into_iter().filter(|id| *id != 0) {
        let Some(read) = read(id) else { continue };
        has_picture = true;
        let read = read.and_then(|format| {
            if id == png_id {
                let (w, h) = png_dimensions(&format.bytes).ok_or(ReadError::Unavailable)?;
                if w.max(h) > MAX_DIM {
                    return Err(ReadError::PngDimensions);
                }
                if !valid_dimensions(w, h) {
                    return Err(if w == 0 || h == 0 { ReadError::Unavailable } else { ReadError::TooLarge });
                }
            }
            Ok(format)
        });
        match read {
            Ok(format) => return Ok(Some(format)),
            Err(ReadError::TooLarge) => too_large = true,
            Err(ReadError::PngDimensions) => too_wide = true,
            Err(ReadError::DraftFull) => draft_full = true,
            Err(ReadError::AppFull) => app_full = true,
            Err(ReadError::Unavailable) => {}
        }
    }
    if app_full {
        Err(budget::APP_SIZE)
    } else if draft_full {
        Err(DRAFT_SIZE)
    } else if too_large {
        Err(PICTURE_SIZE)
    } else if too_wide {
        Err(PICTURE_DIMENSIONS)
    } else if has_picture {
        Err("Chat couldn’t read the clipboard picture.")
    } else {
        Ok(None)
    }
}

pub(in crate::view::chat) struct PreparedPicture {
    formats: Vec<(u32, PreparedBlock)>,
    bytes: usize,
}

impl PreparedPicture {
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    /// None: the picture goes in through the clipboard and Alt+V.
    pub(in crate::view::chat) fn paste(&self) -> Option<&[u8]> {
        None
    }

    #[cfg(test)]
    pub fn sample() -> Self {
        Self { formats: Vec::new(), bytes: 0 }
    }
}

pub(in crate::view::chat) fn prepare(
    picture: &Picture,
    wake: Option<crate::view::Wake>,
) -> Result<Task<PreparedPicture>, &'static str> {
    let source = picture.format.clone();
    Task::start(Lane::Handoff, wake, move || {
        let mut formats = Vec::new();
        let mut bytes = source.bytes.len();
        if !matches!(source.id, DIB | DIB_V5) {
            let size = dib_size(&source.bytes).ok_or(WRITE)?;
            let block = PreparedBlock::fill(DIB_V5, size, |out| png_into_dib(&source.bytes, out)).ok_or(WRITE)?;
            formats.push((DIB_V5, block));
            bytes += size;
        }
        formats.push((source.id, PreparedBlock::copy(source.id, &source.bytes).ok_or(WRITE)?));
        Ok(PreparedPicture { formats, bytes })
    })
}

struct Session {
    _permit: Permit,
    owner: Owner,
    markers: StagingMarkers,
    excluded: u32,
    report: RestoreReport,
    wake: Option<crate::view::Wake>,
}

pub(in crate::view::chat) struct Lease {
    session: Option<Session>,
    saved: Option<Vec<Entry>>,
    failed: bool,
}

impl Lease {
    pub fn start(report: RestoreReport, wake: Option<crate::view::Wake>) -> Result<Self, StartError> {
        if STAGING.swap(true, Ordering::AcqRel) {
            return Err(StartError::Busy);
        }
        let _permit = Permit;
        let owner = Owner::new().map_err(StartError::Other)?;
        let markers = StagingMarkers::register().ok_or(StartError::Other(WRITE))?;
        // SAFETY: The format name is static and NUL terminated. It opts temporary pictures out of
        // Windows clipboard history and sync.
        let excluded = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        if excluded == 0 {
            return Err(StartError::Other(WRITE));
        }
        let session = Session { _permit, owner, markers, excluded, report, wake };
        Ok(Self { session: Some(session), saved: None, failed: false })
    }

    pub fn show(&mut self, picture: PreparedPicture, allow_loss: bool) -> Result<(), ShowError> {
        let session = self.session.as_ref().unwrap();
        let write_failed = ShowError::Other(WRITE);
        // The worker already prepared the large global blocks. Only the two tiny tags need
        // allocation here. Back up the clipboard under the same lock used for the replacement.
        let owner = (session.owner.0 as usize as u64).to_le_bytes();
        let mut markers = session
            .markers
            .payloads(&owner)
            .into_iter()
            .map(|(format, bytes)| Entry::bytes(format, bytes))
            .collect::<Option<Vec<_>>>()
            .ok_or(write_failed)?;
        let mut entries = vec![Entry::bytes(session.excluded, &[0; 4]).ok_or(write_failed)?];
        entries.extend(picture.formats.into_iter().map(|(id, block)| block.into_entry(id)));
        let open = Open::new(Some(&session.owner)).map_err(ShowError::Other)?;
        if self.saved.is_some() {
            if !session.owner.owns(session.markers.current) {
                return Err(ShowError::Other(CHANGED));
            }
        } else {
            // A second Switch window must not take our staged image as its backup.
            if open.staged_picture(session.markers) {
                return Err(ShowError::Other(super::BUSY));
            }
            self.saved = Some(open.save().for_send(allow_loss)?);
        }
        if !open.empty() {
            return Err(write_failed);
        }
        if !open.publish(&mut markers) {
            // Both versions need their marker. Clear a partially published set before restoring
            // under the same clipboard lock.
            let mut saved = self.saved.take().unwrap();
            if !open.empty() || !open.publish(&mut saved) {
                self.failed = true;
            }
            return Err(write_failed);
        }
        open.publish(&mut entries).then_some(()).ok_or(write_failed)
    }

    pub fn unchanged(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.owner.owns(session.markers.current))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.saved.is_none() && !self.failed {
            return;
        }
        let saved = self.saved.take().unwrap_or_default();
        let session = self.session.take().unwrap();
        let failed = self.failed;
        let wake = session.wake.clone();
        // The permit makes this slot exclusive. Move the HWND itself, not its number, so the
        // owner stays alive until the final attempt. Every clipboard call stays on the UI thread.
        schedule_restore(&PENDING, Pending { session, saved, retry: Retry::default(), failed }, wake.as_deref());
    }
}

fn schedule_restore<T>(
    slot: &'static std::thread::LocalKey<RefCell<Option<T>>>,
    work: T,
    wake: Option<&(dyn Fn() + Send + Sync)>,
) {
    slot.with_borrow_mut(|pending| {
        debug_assert!(pending.is_none());
        *pending = Some(work);
    });
    if let Some(wake) = wake {
        wake();
    }
}

struct Pending {
    session: Session,
    saved: Vec<Entry>,
    retry: Retry,
    failed: bool,
}

#[derive(Clone, Copy, Default)]
struct Retry {
    next: Option<Instant>,
    deadline: Option<Instant>,
}

enum Attempt {
    Kept, // Restored, or somebody else copied something and it stays.
    Busy,
    Failed,
}

impl Retry {
    fn poll(&mut self, now: Instant, attempt: impl FnOnce() -> Attempt) -> RestorePoll {
        if let Some(next) = self.next.filter(|next| now < *next) {
            return RestorePoll::Wait(next);
        }
        let deadline = *self.deadline.get_or_insert(now + RESTORE_LIMIT);
        let poll = match attempt() {
            Attempt::Kept => RestorePoll::Done { failed: false },
            Attempt::Failed => RestorePoll::Done { failed: true },
            Attempt::Busy if now < deadline => RestorePoll::Wait((now + RETRY_INTERVAL).min(deadline)),
            Attempt::Busy => RestorePoll::Done { failed: true },
        };
        if let RestorePoll::Wait(at) = poll {
            self.next = Some(at);
        }
        poll
    }
}

impl Pending {
    fn restore(&mut self) -> Attempt {
        if self.failed {
            return Attempt::Failed;
        }
        let Session { owner, markers, .. } = &self.session;
        if !owner.owns(markers.current) {
            return Attempt::Kept;
        }
        let Ok(open) = Open::new(Some(owner)) else { return Attempt::Busy };
        // Recheck under OpenClipboard, so we do not override a copy that raced the open.
        if !owner.owns(markers.current) {
            return Attempt::Kept;
        }
        if open.empty() && open.publish(&mut self.saved) { Attempt::Kept } else { Attempt::Failed }
    }
}

pub(in crate::view::chat) fn restore_tick(now: Instant) -> (RestorePoll, Option<RestoreReport>) {
    PENDING.with_borrow_mut(|slot| {
        let Some(pending) = slot else { return (RestorePoll::Idle, None) };
        let mut retry = pending.retry;
        let result = retry.poll(now, || pending.restore());
        pending.retry = retry;
        let report = if let RestorePoll::Done { failed } = result {
            let pending = slot.take().unwrap();
            failed.then(|| {
                pending.session.report.set_failed(true);
                pending.session.report
            })
        } else {
            None
        };
        (result, report)
    })
}

pub(in crate::view::chat) fn shutdown() -> bool {
    drain(|| restore_tick(Instant::now()).0, |at| std::thread::sleep(at.saturating_duration_since(Instant::now())))
}

fn drain(mut tick: impl FnMut() -> RestorePoll, mut wait: impl FnMut(Instant)) -> bool {
    loop {
        match tick() {
            RestorePoll::Idle => return true,
            RestorePoll::Wait(at) => wait(at),
            RestorePoll::Done { failed } => return !failed,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn staging_writes_both_markers_and_readers_prefer_the_owner_bound_one() {
        let markers = StagingMarkers { current: 2, legacy: 1 };
        let owner = 42u64.to_le_bytes();
        let written = markers.payloads(&owner);
        assert!(written.contains(&(markers.legacy, &[1])), "v0.1.22 sees its staging marker");
        let available = |format| written.iter().any(|&(id, _)| id == format);
        let matches = |format, expected: &[u8]| written.contains(&(format, expected));
        assert_eq!(
            copy_if_unstaged(markers.staged_by(42, available, matches, || panic!("v2 present")), || {
                panic!("would empty the clipboard")
            }),
            Err(super::super::BUSY)
        );
        assert_eq!(
            copy_if_unstaged(markers.staged_by(43, available, matches, || panic!("v2 present")), || true),
            Ok(()),
            "manager republished both formats under a new owner"
        );
    }

    #[test]
    fn a_legacy_marker_is_busy_only_for_a_live_switch_owner() {
        let markers = StagingMarkers { current: 2, legacy: 1 };
        let available = |format| format == markers.legacy;
        let matches = |format, expected: &[u8]| format == markers.legacy && expected == [1];
        let path = |image: &str| image.encode_utf16().collect::<Vec<_>>();
        assert_eq!(
            copy_if_unstaged(
                markers
                    .staged_by(42, available, matches, || { switch_image(&path(r"C:\Old Install\CLAUDE-SWITCH.EXE")) }),
                || panic!("would overwrite the old Switch")
            ),
            Err(super::super::BUSY)
        );
        assert_eq!(
            copy_if_unstaged(
                markers.staged_by(43, available, matches, || { switch_image(&path(r"C:\Tools\ClipboardManager.exe")) }),
                || true
            ),
            Ok(())
        );
        assert!(!markers.staged_by(42, available, matches, || false), "the legacy owner exited");
        assert!(!markers.staged_by(0, available, matches, || panic!("no owner")));
    }

    #[test]
    fn copying_draft_text_keeps_lf_and_mixed_endings_in_native_clipboard_data() {
        for text in ["a\nb\n", "\r\n\u{e000}\tb\rc\n"] {
            let bytes = super::encode_text(text);
            let units: Vec<_> = bytes.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
            assert_eq!(units.last(), Some(&0));
            assert_eq!(super::decode_text(&units), text);
        }
    }

    #[test]
    fn windows_clipboard_decodes_a_long_paste_verbatim_before_card_creation() {
        let text = "🍎\r\nsecond\u{7}\r\nthird\tline\r\nfourth";
        let block: Vec<_> = text.encode_utf16().chain([0, 42]).collect();
        let decoded = super::decode_text(&block);
        assert_eq!(decoded.as_bytes(), text.as_bytes());
        assert!(claude_switch_core::pastes::long(&decoded));
    }

    #[test]
    fn unicode_clipboard_text_keeps_crlf_tabs_and_private_use() {
        let text = "\r\n\u{e000}\t\r\n";
        let block: Vec<_> = text.encode_utf16().chain([0, 42]).collect();
        assert_eq!(super::decode_text(&block), text);
    }

    use super::*;

    #[test]
    fn a_picture_snapshot_stops_at_the_first_supported_flavour() {
        let png = 0xc000;
        let mut header = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        header.extend_from_slice(&[0, 0, 0x1e, 0, 0, 0, 8, 0x70]); // 7680 × 2160
        let mut reads = Vec::new();
        let result = preferred_picture(png, true, |id| {
            reads.push(id);
            Some(Ok(Format { id, bytes: header.clone().into(), charge: None }))
        });
        assert_eq!(result.unwrap().unwrap().id, png);
        assert_eq!(reads, [png]);

        reads.clear();
        let result = preferred_picture(png, true, |id| {
            reads.push(id);
            Some(if id == png {
                Err(ReadError::TooLarge)
            } else {
                Ok(Format { id, bytes: Box::new([1]), charge: None })
            })
        });
        assert_eq!(result.unwrap().unwrap().id, DIB_V5);
        assert_eq!(reads, [png, DIB_V5]);
        assert_eq!(preferred_picture(png, true, |_| Some(Err(ReadError::TooLarge))), Err(PICTURE_SIZE));
        assert_eq!(preferred_picture(png, true, |_| Some(Err(ReadError::DraftFull))), Err(DRAFT_SIZE));
        assert_eq!(preferred_picture(png, true, |_| Some(Err(ReadError::AppFull))), Err(budget::APP_SIZE));
    }

    #[test]
    fn synthesized_formats_do_not_matter_but_outside_copies_win() {
        // A renderer can change the sequence while the same owner and marker remain.
        let seq = std::cell::Cell::new(8);
        let own_marker = || {
            seq.set(9);
            true
        };
        assert!(is_ours(1, 1, own_marker, || 1));
        assert_eq!(seq.get(), 9);
        assert!(!is_ours(1, 1, || false, || 1));
        assert!(!is_ours(1, 2, || true, || 2));
        assert!(!is_ours(1, 1, || true, || 2), "outside copy during the probe");
    }

    #[test]
    fn restoring_retries_only_busy_and_expires_even_during_shutdown() {
        let now = Instant::now();
        assert_eq!(Retry::default().poll(now, || Attempt::Failed), RestorePoll::Done { failed: true });
        assert_eq!(Retry::default().poll(now, || Attempt::Kept), RestorePoll::Done { failed: false });

        let mut retry = Retry::default();
        assert_eq!(retry.poll(now, || Attempt::Busy), RestorePoll::Wait(now + RETRY_INTERVAL));
        assert_eq!(retry.poll(now, || panic!("too early")), RestorePoll::Wait(now + RETRY_INTERVAL));
        assert_eq!(retry.poll(now + RESTORE_LIMIT, || Attempt::Busy), RestorePoll::Done { failed: true });

        // A first wake long after scheduling still gets the entire retry window.
        let mut retry = Retry::default();
        let late = now + Duration::from_secs(30);
        let clock = std::cell::Cell::new(late);
        let attempts = std::cell::Cell::new(0);
        let kept = drain(
            || {
                retry.poll(clock.get(), || {
                    attempts.set(attempts.get() + 1);
                    Attempt::Busy
                })
            },
            |at| clock.set(at),
        );
        assert!(!kept);
        assert_eq!(clock.get(), late + RESTORE_LIMIT);
        assert_eq!(attempts.get(), 41);
    }

    #[test]
    fn parking_a_restore_posts_a_wake_without_a_tab_or_a_clipboard() {
        thread_local! {
            static MOCK: RefCell<Option<u32>> = const { RefCell::new(None) };
        }
        let woke = AtomicBool::new(false);
        schedule_restore(
            &MOCK,
            12,
            Some(&|| {
                assert_eq!(MOCK.with_borrow(|work| *work), Some(12));
                woke.store(true, Ordering::Relaxed);
            }),
        );
        assert!(woke.load(Ordering::Relaxed));
        assert_eq!(MOCK.with_borrow_mut(Option::take), Some(12));
    }
}
