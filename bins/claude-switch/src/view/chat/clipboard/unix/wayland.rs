//! Linux: the Wayland clipboard's `image/png`, read through the compositor's data-control protocol
//! (the same route the toolkit's text paste takes through arboard).

use std::io::Read;

use wl_clipboard_rs::paste::{self, ClipboardType, MimeType, Seat};

use super::{MAX_PICTURE_BYTES, Taken, UNREADABLE, taken};

const PNG_TYPE: &str = "image/png";
const NOT_PNG: &str = "Chat can paste a PNG picture only, and the clipboard holds another kind. Copy it as PNG.";
const NO_PROTOCOL: &str = "This desktop doesn’t let Chat read pictures from the clipboard.";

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

/// Reads the clipboard's PNG, at most `room` bytes and never more than a picture may hold, so a
/// huge copy is not held in memory only to be refused. Blocks until the copying application has
/// written it: call it off the UI thread.
pub(super) fn read_png(room: usize) -> Result<Taken, &'static str> {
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
    Ok(taken(bytes, limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_png_is_taken_before_any_other_picture_and_text_is_no_picture() {
        assert_eq!(offer(["text/plain", "image/jpeg", "image/png"]), Offer::Png);
        assert_eq!(offer(["IMAGE/PNG"]), Offer::Png);
        assert_eq!(offer(["image/jpeg", "text/plain"]), Offer::OtherPicture);
        assert_eq!(offer(["text/plain", "text/html", "x-kde-cutselection"]), Offer::Nothing);
        assert_eq!(offer(["img"]), Offer::Nothing);
        assert_eq!(offer([]), Offer::Nothing);
    }
}
