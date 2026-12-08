//! Pictures from the Wayland clipboard: its `image/png`, read through the compositor's data-control
//! protocol (the same route the toolkit's text paste takes through arboard).
//!
//! Chat only reads the clipboard here. A picture is staged as a PNG file whose path is pasted alone
//! on Claude Code's input (`PreparedPicture` in `clipboard.rs`), so nobody's copy is replaced and
//! there is nothing to put back.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use wl_clipboard_rs::paste::{self, ClipboardType, MimeType, Seat};

use super::{
    DRAFT_SIZE, Format, LoadingPicture, MAX_DIM, MAX_PICTURE_BYTES, PICTURE_SIZE, PNG_DIMENSIONS, Picture, budget,
    png_dimensions, png_thumbnail, valid_dimensions,
    worker::{Lane, Task},
};

/// The format id of a picture read here. Off Windows ids name no system format; this one only
/// tells a PNG apart from the samples tests make.
const PNG: u32 = 1;
const PNG_TYPE: &str = "image/png";
const BUSY: &str = "The clipboard is busy. Try again in a moment.";
const UNREADABLE: &str = "Chat couldn’t read the clipboard picture.";
const NOT_PNG: &str = "Chat can paste a PNG picture only, and the clipboard holds another kind. Copy it as PNG.";
const NO_PROTOCOL: &str = "This desktop doesn’t let Chat read pictures from the clipboard.";
/// How long a paste waits for the copying application to hand its picture over. The read runs on
/// a helper thread: an application that never writes must not freeze the window.
const READ_LIMIT: Duration = Duration::from_secs(2);

/// What the clipboard offers, from its list of types.
#[derive(Debug, PartialEq, Eq)]
enum Offer {
    Png,
    /// A picture in a type Chat cannot read (`image/jpeg` without a PNG beside it).
    OtherPicture,
    Nothing,
}

fn offer<'a>(types: impl IntoIterator<Item = &'a str>) -> Offer {
    let mut found = Offer::Nothing;
    for kind in types {
        if kind.eq_ignore_ascii_case(PNG_TYPE) {
            return Offer::Png;
        }
        if kind.get(..6).is_some_and(|head| head.eq_ignore_ascii_case("image/")) {
            found = Offer::OtherPicture;
        }
    }
    found
}

enum Taken {
    Nothing,
    Bytes(Vec<u8>),
    TooLarge(&'static str),
}

/// Reads the clipboard's PNG, at most `room` bytes and never more than a picture may hold, so a
/// huge copy is not held in memory only to be refused. Blocks until the copying application has
/// written it: call it off the UI thread.
fn read_png(room: usize) -> Result<Taken, &'static str> {
    use paste::Error;
    let types = match paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
        Ok(types) => types,
        Err(Error::MissingProtocol { .. }) => return Err(NO_PROTOCOL),
        // No Wayland (an X11 session is not ported yet), no seat, or an empty clipboard.
        Err(_) => return Ok(Taken::Nothing),
    };
    match offer(types.iter().map(String::as_str)) {
        Offer::Png => {}
        Offer::OtherPicture => return Err(NOT_PNG),
        Offer::Nothing => return Ok(Taken::Nothing),
    }
    let (pipe, kind) =
        match paste::get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Specific(PNG_TYPE)) {
            Ok(contents) => contents,
            // Replaced between the two requests by something with no picture.
            Err(Error::ClipboardEmpty | Error::NoMimeType) => return Ok(Taken::Nothing),
            Err(_) => return Err(UNREADABLE),
        };
    // A specific type falls back to text when the copy changed meanwhile.
    if !kind.eq_ignore_ascii_case(PNG_TYPE) {
        return Ok(Taken::Nothing);
    }
    let limit = room.min(MAX_PICTURE_BYTES);
    let mut bytes = Vec::new();
    pipe.take(limit as u64 + 1).read_to_end(&mut bytes).map_err(|_| UNREADABLE)?;
    Ok(if bytes.len() <= limit {
        Taken::Bytes(bytes)
    } else if limit == MAX_PICTURE_BYTES {
        Taken::TooLarge(PICTURE_SIZE)
    } else {
        Taken::TooLarge(DRAFT_SIZE)
    })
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
    if w.max(h) > MAX_DIM {
        return Err(PNG_DIMENSIONS);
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
        (!self.0.swap(true, Ordering::AcqRel)).then_some(Entered(self))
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
            let _ = send.send(read_png(room));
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
    fn a_png_is_taken_before_any_other_picture_and_text_is_no_picture() {
        assert_eq!(offer(["text/plain", "image/jpeg", "image/png"]), Offer::Png);
        assert_eq!(offer(["IMAGE/PNG"]), Offer::Png);
        assert_eq!(offer(["image/jpeg", "text/plain"]), Offer::OtherPicture);
        assert_eq!(offer(["text/plain", "text/html", "x-kde-cutselection"]), Offer::Nothing);
        assert_eq!(offer(["img"]), Offer::Nothing);
        assert_eq!(offer([]), Offer::Nothing);
    }

    #[test]
    fn a_png_is_checked_for_size_room_and_sides_as_on_windows() {
        assert_eq!(accept(&png(7680, 2160), usize::MAX), Ok(()));
        assert_eq!(accept(&png(7680, 2160), 10), Err(DRAFT_SIZE));
        assert_eq!(accept(&png(8193, 1), usize::MAX), Err(PNG_DIMENSIONS));
        assert_eq!(accept(&png(8192, 8192), usize::MAX), Err(PICTURE_SIZE));
        assert_eq!(accept(&png(0, 5), usize::MAX), Err(UNREADABLE));
        assert_eq!(accept(b"GIF89a", usize::MAX), Err(UNREADABLE));
        assert_eq!(accept(&vec![0; MAX_PICTURE_BYTES + 1], usize::MAX), Err(PICTURE_SIZE));
    }
}
