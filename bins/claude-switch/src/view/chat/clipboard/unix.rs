//! Pictures from the clipboard off Windows: its PNG, read on a helper thread by the system's
//! reader (`unix/wayland.rs` on Linux, `unix/mac.rs` on macOS), then checked and loaded here.
//!
//! Chat only reads the clipboard here. A picture is staged as a PNG file whose path is pasted alone
//! on Claude Code's input (`PreparedPicture` in `clipboard.rs`), so nobody's copy is replaced and
//! there is nothing to put back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::{
    DRAFT_SIZE, Format, LoadingPicture, MAX_DIM, MAX_PICTURE_BYTES, PICTURE_DIMENSIONS, PICTURE_SIZE, Picture, budget,
    png_dimensions, png_thumbnail, valid_dimensions,
    worker::{Lane, Task},
};

#[cfg(target_os = "macos")]
#[path = "unix/mac.rs"]
mod system;
#[cfg(not(target_os = "macos"))]
#[path = "unix/wayland.rs"]
mod system;

/// The format id of a picture read here. Off Windows ids name no system format; this one only
/// tells a PNG apart from the samples tests make.
const PNG: u32 = 1;
const BUSY: &str = "The clipboard is busy. Try again in a moment.";
const UNREADABLE: &str = "Chat couldn’t read the clipboard picture.";
/// How long a paste waits for the copying application to hand its picture over. The read runs on
/// a helper thread: an application that never writes must not freeze the window.
const READ_LIMIT: Duration = Duration::from_secs(2);

enum Taken {
    Nothing,
    Bytes(Vec<u8>),
    TooLarge(&'static str),
}

/// What `bytes` read with at most `limit + 1` allowed are: the picture, or too large for a
/// picture or for the draft's room.
fn taken(bytes: Vec<u8>, limit: usize) -> Taken {
    if bytes.len() <= limit { Taken::Bytes(bytes) } else { too_large(limit) }
}

/// A picture over `limit`: too large for any picture when that is the picture limit, else for
/// the draft's room.
fn too_large(limit: usize) -> Taken {
    Taken::TooLarge(if limit == MAX_PICTURE_BYTES { PICTURE_SIZE } else { DRAFT_SIZE })
}

/// The size and side checks the Windows half makes for its PNG, in the same order.
fn accept(bytes: &[u8], room: usize) -> Result<(), &'static str> {
    if bytes.len() > MAX_PICTURE_BYTES {
        return Err(PICTURE_SIZE);
    }
    if bytes.len() > room {
        return Err(DRAFT_SIZE);
    }
    let (w, h) = png_dimensions(bytes).ok_or(UNREADABLE)?;
    check_sides(w, h)
}

/// The side checks both halves make before anything is decoded or encoded: no side over
/// [`MAX_DIM`], no empty side, and an area a picture may have.
fn check_sides(w: u32, h: u32) -> Result<(), &'static str> {
    if w.max(h) > MAX_DIM {
        return Err(PICTURE_DIMENSIONS);
    }
    if !valid_dimensions(w, h) {
        return Err(if w == 0 || h == 0 { UNREADABLE } else { PICTURE_SIZE });
    }
    Ok(())
}

/// One clipboard read at a time: a read the copying application never answers blocks its thread
/// for good, and a paste while it does gets [`BUSY`] instead of another blocked thread.
struct Gate(AtomicBool);

/// A read that holds the [`Gate`]; dropping it lets the next one in.
struct Entered(&'static Gate);

impl Gate {
    fn enter(&'static self) -> Option<Entered> {
        // Lazy: an eager guard built for a refused entry would clear the flag the running read holds.
        (!self.0.swap(true, Ordering::AcqRel)).then(|| Entered(self))
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

static READER: Gate = Gate(AtomicBool::new(false));

pub(in crate::view::chat) fn picture(
    room: usize,
    wake: Option<crate::view::Wake>,
) -> Result<Option<LoadingPicture>, &'static str> {
    let entered = READER.enter().ok_or(BUSY)?;
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("clipboard-picture".into())
        .spawn(move || {
            let _entered = entered;
            let _ = send.send(system::read_png(room));
        })
        .map_err(|_| UNREADABLE)?;
    let bytes = match receive.recv_timeout(READ_LIMIT) {
        Ok(read) => read?,
        // The thread keeps the gate until its read ends, and its picture is dropped then.
        Err(mpsc::RecvTimeoutError::Timeout) => return Err(BUSY),
        Err(mpsc::RecvTimeoutError::Disconnected) => return Err(UNREADABLE),
    };
    let bytes = match bytes {
        Taken::Nothing => return Ok(None),
        Taken::TooLarge(error) => return Err(error),
        Taken::Bytes(bytes) => bytes,
    };
    accept(&bytes, room)?;
    let charge = budget::DRAFT_PICTURES.reserve(bytes.len()).ok_or(budget::APP_SIZE)?;
    let format = Format { id: PNG, bytes: bytes.into_boxed_slice(), charge: Some(charge) };
    let size = format.bytes.len();
    let task = Task::start(Lane::Preview, wake, move || {
        let thumbnail = png_thumbnail(&format.bytes).ok_or("Chat couldn’t decode the clipboard PNG.")?;
        Ok(Picture { format: std::sync::Arc::new(format), thumbnail: Some(thumbnail) })
    })?;
    Ok(Some(LoadingPicture { bytes: size, task }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_read_waits_until_the_first_has_ended() {
        static GATE: Gate = Gate(AtomicBool::new(false));
        let first = GATE.enter().expect("the first read goes in");
        assert!(GATE.enter().is_none(), "a second read is refused while the first runs");
        assert!(GATE.enter().is_none(), "a refused read does not let a third one in");
        assert!(GATE.0.load(Ordering::Acquire), "the gate stays held by the first read");
        drop(first);
        assert!(GATE.enter().is_some(), "the next read goes in once the first has ended");
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        bytes.extend(w.to_be_bytes());
        bytes.extend(h.to_be_bytes());
        bytes
    }

    #[test]
    fn sides_over_the_limits_are_refused_before_any_decode() {
        assert_eq!(check_sides(7680, 2160), Ok(()));
        assert_eq!(check_sides(u32::MAX, 1), Err(PICTURE_DIMENSIONS));
        assert_eq!(check_sides(1, MAX_DIM + 1), Err(PICTURE_DIMENSIONS));
        assert_eq!(check_sides(8192, 8192), Err(PICTURE_SIZE));
        assert_eq!(check_sides(0, 5), Err(UNREADABLE));
        assert_eq!(check_sides(5, 0), Err(UNREADABLE));
    }

    #[test]
    fn a_png_is_checked_for_size_room_and_sides_as_on_windows() {
        assert_eq!(accept(&png(7680, 2160), usize::MAX), Ok(()));
        assert_eq!(accept(&png(7680, 2160), 10), Err(DRAFT_SIZE));
        assert_eq!(accept(&png(8193, 1), usize::MAX), Err(PICTURE_DIMENSIONS));
        assert_eq!(accept(&png(8192, 8192), usize::MAX), Err(PICTURE_SIZE));
        assert_eq!(accept(&png(0, 5), usize::MAX), Err(UNREADABLE));
        assert_eq!(accept(b"GIF89a", usize::MAX), Err(UNREADABLE));
        assert_eq!(accept(&vec![0; MAX_PICTURE_BYTES + 1], usize::MAX), Err(PICTURE_SIZE));
    }
}
