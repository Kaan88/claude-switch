//! macOS: the general pasteboard's PNG (`public.png`), else its TIFF (`public.tiff`, what many
//! applications put there alone) turned into a PNG by AppKit.

use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF};
use objc2_foundation::{NSArray, NSDictionary};

use super::{MAX_DIM, MAX_PICTURE_BYTES, PICTURE_SIZE, PNG_DIMENSIONS, Taken, UNREADABLE, too_large, valid_dimensions};

/// A TIFF is read up to this size before it is turned into a PNG: a picture's PNG may be several
/// times smaller than its TIFF, so the PNG's own limit is checked after.
const MAX_TIFF_BYTES: usize = 4 * MAX_PICTURE_BYTES;

/// Reads the pasteboard's picture as a PNG, at most `room` bytes and never more than a picture may
/// hold. A copying application that promised its data writes it now, so call it off the UI thread.
pub(super) fn read_png(room: usize) -> Result<Taken, &'static str> {
    let limit = room.min(MAX_PICTURE_BYTES);
    if limit == 0 {
        // No room: nothing is read, let alone decoded.
        return Ok(too_large(limit));
    }
    // SAFETY: the pasteboard types are AppKit's constant strings; NSPasteboard may be read from
    // any thread.
    let (png, tiff) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
    let pasteboard = NSPasteboard::generalPasteboard();
    let Some(kind) = pasteboard.availableTypeFromArray(&NSArray::from_slice(&[png, tiff])) else {
        return Ok(Taken::Nothing);
    };
    let Some(data) = pasteboard.dataForType(&kind) else {
        // Replaced since, or the copying application did not deliver.
        return Ok(Taken::Nothing);
    };
    if &*kind == png {
        if data.len() > limit {
            return Ok(too_large(limit));
        }
        return Ok(Taken::Bytes(data.to_vec()));
    }
    if data.len() > MAX_TIFF_BYTES {
        return Ok(too_large(MAX_PICTURE_BYTES));
    }
    let rep = NSBitmapImageRep::imageRepWithData(&data).ok_or(UNREADABLE)?;
    // The sides are checked before the re-encode, which is what costs memory and time.
    let side = |n: isize| u32::try_from(n).unwrap_or(u32::MAX);
    let (w, h) = (side(rep.pixelsWide()), side(rep.pixelsHigh()));
    if w.max(h) > MAX_DIM {
        return Err(PNG_DIMENSIONS);
    }
    if !valid_dimensions(w, h) {
        return Err(if w == 0 || h == 0 { UNREADABLE } else { PICTURE_SIZE });
    }
    // SAFETY: an empty dictionary is valid properties for any file type.
    let encoded = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
    let encoded = encoded.ok_or(UNREADABLE)?;
    if encoded.len() > limit {
        return Ok(too_large(limit));
    }
    Ok(Taken::Bytes(encoded.to_vec()))
}
