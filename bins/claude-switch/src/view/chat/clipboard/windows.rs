//! A temporary Windows clipboard lease for Alt+V. Do not overwrite another application's copy.

use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
use windows_sys::w;

use super::{Format, MAX_BYTES, MAX_DRAFT_BYTES, Picture, dib, png};

const BITMAP: u32 = 2;
const DIB: u32 = 8;
const DIB_V5: u32 = 17;
const BUSY: &str = "The clipboard is busy. Try again in a moment.";
const UNSAVED: &str = "Chat can’t safely put the current clipboard contents back. Copy plain text and try again.";
const WRITE: &str = "Chat couldn’t put the picture on the clipboard.";
static STAGING: AtomicBool = AtomicBool::new(false);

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

    fn published_sequence(&self) -> Option<u32> {
        let seq = sequence();
        // SAFETY: The owner is still alive. An outside copy between CloseClipboard and this
        // read must not be mistaken for the sequence of our newly published picture.
        (seq != 0 && unsafe { GetClipboardOwner() } == self.0 && sequence() == seq).then_some(seq)
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: Our window belongs to this thread and no formats use delayed rendering.
        unsafe { DestroyWindow(self.0) };
    }
}

struct Open;

impl Open {
    fn new(owner: Option<&Owner>) -> Result<Self, &'static str> {
        let hwnd = owner.map_or(null_mut(), |o| o.0);
        // SAFETY: `hwnd` is either null for reading or our live, thread-local window.
        if unsafe { OpenClipboard(hwnd) } == 0 { Err(BUSY) } else { Ok(Self) }
    }

    fn available(&self, id: u32) -> bool {
        // SAFETY: No pointers; the caller holds the open clipboard.
        id != 0 && unsafe { IsClipboardFormatAvailable(id) } != 0
    }

    fn read(&self, id: u32, limit: usize) -> Option<Format> {
        // SAFETY: Only HGLOBAL formats reach this method. This guard keeps the clipboard open;
        // the OS owns the handle, so lock it only long enough to copy its bounded contents.
        unsafe {
            let handle = GetClipboardData(id);
            let size = if handle.is_null() { 0 } else { GlobalSize(handle) };
            if size == 0 || size > limit {
                return None;
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size).into();
            GlobalUnlock(handle);
            Some(Format { id, bytes })
        }
    }

    fn save(&self) -> Result<Vec<Format>, &'static str> {
        let mut saved = Vec::new();
        let mut left = MAX_DRAFT_BYTES;
        let mut id = 0;
        let mut bitmap = false;
        loop {
            // SAFETY: Enumeration and its error check are on the same thread with the clipboard open.
            id = unsafe { EnumClipboardFormats(id) };
            if id == 0 {
                if unsafe { GetLastError() } != 0 {
                    return Err(UNSAVED);
                }
                break;
            }
            if id == BITMAP {
                // Windows also exposes this non-HGLOBAL format as a DIB. Restoring that DIB
                // lets Windows synthesize the bitmap handle again.
                bitmap = true;
                continue;
            }
            // Standard HGLOBAL data and registered formats backed by global memory. Refuse
            // owner-display, private handles, palettes and metafiles rather than dropping them.
            if !matches!(id, 1 | 4..=8 | 10..=13 | 15..=17 | 0xc000..=0xffff) || saved.len() == 64 {
                return Err(UNSAVED);
            }
            let format = self.read(id, left).ok_or(UNSAVED)?;
            left -= format.bytes.len();
            saved.push(format);
        }
        if bitmap && !saved.iter().any(|f| matches!(f.id, DIB | DIB_V5)) {
            saved.push(self.read(DIB, left).ok_or(UNSAVED)?);
        }
        Ok(saved)
    }

    fn replace(&self, formats: &[Format]) -> Result<(), &'static str> {
        // Allocate everything before EmptyClipboard. Only a successful SetClipboardData
        // transfers an allocation's ownership to the OS.
        let mut data = formats.iter().map(|f| Global::new(&f.bytes)).collect::<Option<Vec<_>>>().ok_or(WRITE)?;
        // SAFETY: The clipboard is open on this thread with our live owner window.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(WRITE);
        }
        for (f, block) in formats.iter().zip(&mut data) {
            if unsafe { SetClipboardData(f.id, block.0) }.is_null() {
                return Err(WRITE);
            }
            block.0 = null_mut();
        }
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: Guard for a successful OpenClipboard on this thread.
        unsafe { CloseClipboard() };
    }
}

struct Global(HGLOBAL);

impl Global {
    fn new(bytes: &[u8]) -> Option<Self> {
        // SAFETY: Movable global memory is required by SetClipboardData. Copy exactly the
        // allocated size and unlock before passing ownership to Windows.
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if handle.is_null() {
                return None;
            }
            let block = Self(handle);
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            GlobalUnlock(handle);
            Some(block)
        }
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: A non-null allocation is still ours.
            unsafe { GlobalFree(self.0) };
        }
    }
}

fn sequence() -> u32 {
    // SAFETY: No pointers; zero is the documented unavailable result.
    unsafe { GetClipboardSequenceNumber() }
}

pub(in crate::view::chat) fn picture() -> Result<Option<Picture>, &'static str> {
    if STAGING.load(Ordering::Acquire) {
        return Err(BUSY);
    }
    // SAFETY: The registered name is static and NUL terminated.
    let png_id = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    let open = Open::new(None)?;
    let mut formats = Vec::new();
    let mut left = MAX_BYTES;
    for id in [DIB_V5, DIB, png_id] {
        if open.available(id)
            && let Some(format) = open.read(id, left)
        {
            left -= format.bytes.len();
            formats.push(format);
        }
    }
    if formats.is_empty() {
        return if [BITMAP, DIB_V5, DIB, png_id].into_iter().any(|id| open.available(id)) {
            Err("Chat couldn’t keep this picture. Try copying a smaller picture.")
        } else {
            Ok(None)
        };
    }
    drop(open);
    let thumbnail = formats.iter().find_map(|f| if f.id == png_id { png(&f.bytes) } else { dib(&f.bytes) });
    Ok(Some(Picture { formats, thumbnail }))
}

struct Saved {
    _permit: Permit,
    formats: Vec<Format>,
    seq: u32,
}

impl Saved {
    fn restore(&self) -> Result<(), &'static str> {
        // An outside copy wins, including one that happened while opening the clipboard.
        if self.seq == 0 || self.seq != sequence() {
            return Ok(());
        }
        let owner = Owner::new()?;
        let open = Open::new(Some(&owner))?;
        if self.seq == sequence() { open.replace(&self.formats) } else { Ok(()) }
    }
}

pub(in crate::view::chat) struct Lease {
    owner: Owner,
    permit: Option<Permit>,
    saved: Option<Saved>,
}

impl Lease {
    pub fn start() -> Result<Self, &'static str> {
        if STAGING.swap(true, Ordering::AcqRel) {
            return Err(BUSY);
        }
        let permit = Permit;
        Ok(Self { owner: Owner::new()?, permit: Some(permit), saved: None })
    }

    pub fn show(&mut self, picture: &Picture) -> Result<(), &'static str> {
        if picture.formats.is_empty() {
            return Err(WRITE);
        }
        // SAFETY: The registered name is static and NUL terminated. The temporary image
        // is for Claude Code, not Windows clipboard history or sync.
        let excluded = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        if excluded == 0 {
            return Err(WRITE);
        }
        let open = Open::new(Some(&self.owner))?;
        let before = sequence();
        if before == 0 || self.saved.as_ref().is_some_and(|saved| saved.seq != before) {
            return Err(BUSY);
        }
        if self.saved.is_none() {
            let formats = open.save()?;
            // Until this window owns the clipboard, there is nothing to restore.
            self.saved = Some(Saved { _permit: self.permit.take().unwrap(), formats, seq: 0 });
        }
        let mut formats = vec![Format { id: excluded, bytes: [0; 4].into() }];
        formats.extend_from_slice(&picture.formats);
        let result = open.replace(&formats);
        drop(open);
        self.saved.as_mut().unwrap().seq = self.owner.published_sequence().unwrap_or(0);
        result
    }

    pub fn unchanged(&self) -> bool {
        self.saved.as_ref().is_some_and(|saved| Some(saved.seq) == self.owner.published_sequence())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(saved) = self.saved.take() else { return };
        if saved.restore() == Err(BUSY) {
            // A helper may still have the clipboard open on interruption. Retry briefly off
            // the UI thread; keep the permit until done and abandon the old data on a new copy.
            let _ = std::thread::Builder::new().name("clipboard-restore".into()).spawn(move || {
                for _ in 0..40 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    if saved.restore() != Err(BUSY) {
                        break;
                    }
                }
            });
        }
    }
}
