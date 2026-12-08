//! macOS: the general pasteboard's PNG (`public.png`), else its TIFF (`public.tiff`, what many
//! applications put there alone) turned into a PNG by AppKit.

use std::ffi::c_void;
use std::ptr;

use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF};
use objc2_core_foundation::{CFData, CFNumber, CFString};
use objc2_foundation::{NSArray, NSData, NSDictionary};
use objc2_image_io::{CGImageSource, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth};

use super::{MAX_PICTURE_BYTES, Taken, UNREADABLE, check_sides, too_large};

/// A TIFF larger than this (192 MiB) is refused before ImageIO or AppKit look at it. The PNG's own
/// limit is checked after the re-encode, as a picture's PNG may be several times smaller than its
/// TIFF. Twice the picture limit holds, give or take its header, an uncompressed TIFF of the
/// largest area [`check_sides`] lets through at 16 bits per channel (RGBA, 8 bytes a pixel); a
/// larger one would have to be deeper still or carry several pages, and is not worth decoding.
const MAX_TIFF_BYTES: usize = 2 * MAX_PICTURE_BYTES;

/// The TIFF's first image's sides in pixels, read from its header by ImageIO without decoding any
/// pixels. `None` when ImageIO finds no image or no sides. A side past `u32` reads as `u32::MAX`
/// and a negative one as 0, so [`check_sides`] refuses both.
fn tiff_sides(data: &NSData) -> Option<(u32, u32)> {
    // NSData and CFData are toll-free bridged: the pasteboard's bytes are handed to ImageIO as they
    // are, without a copy (a TIFF may be up to `MAX_TIFF_BYTES`).
    let bytes: &CFData = data.as_ref();
    // SAFETY: `bytes` is a live CFData and no options is allowed; a source it cannot read is `None`.
    // The source retains the data it reads.
    let source = unsafe { CGImageSource::with_data(bytes, None) }?;
    // SAFETY: the source is live; index 0 is the first image, and a missing one is `None`.
    let properties = unsafe { source.properties_at_index(0, None) }?;
    let side = |key: &'static CFString| {
        // SAFETY: the key is a live CFString and the dictionary maps CFStrings to CFTypes; a value
        // it holds is borrowed from it and lives as long as `properties`, which outlives this use.
        let value = unsafe { properties.value(ptr::from_ref::<CFString>(key).cast::<c_void>()) };
        if value.is_null() {
            return None;
        }
        // SAFETY: ImageIO stores these two properties as CFNumbers.
        let number = unsafe { &*value.cast::<CFNumber>() };
        Some(u32::try_from(number.as_i64()?.max(0)).unwrap_or(u32::MAX))
    };
    // SAFETY: the keys are ImageIO's constant strings.
    let (width, height) = unsafe { (kCGImagePropertyPixelWidth, kCGImagePropertyPixelHeight) };
    Some((side(width)?, side(height)?))
}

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
    // The sides are read from the header and checked before AppKit decodes the TIFF: a small,
    // highly compressed one can expand to a huge bitmap.
    let (w, h) = tiff_sides(&data).ok_or(UNREADABLE)?;
    check_sides(w, h)?;
    let rep = NSBitmapImageRep::imageRepWithData(&data).ok_or(UNREADABLE)?;
    // The decoded sides are checked again before the re-encode, which is what costs memory and time.
    let side = |n: isize| u32::try_from(n).unwrap_or(u32::MAX);
    check_sides(side(rep.pixelsWide()), side(rep.pixelsHigh()))?;
    // SAFETY: an empty dictionary is valid properties for any file type.
    let encoded = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
    let encoded = encoded.ok_or(UNREADABLE)?;
    if encoded.len() > limit {
        return Ok(too_large(limit));
    }
    Ok(Taken::Bytes(encoded.to_vec()))
}
