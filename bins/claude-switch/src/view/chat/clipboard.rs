//! Each draft picture owns a snapshot, not a reference to a changing clipboard.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{Lease, picture, restore_tick, shutdown};

pub(super) const UNSAVED: &str = "Some clipboard contents can’t be put back.";
pub(super) const RESTORE_FAILED: &str = "Chat could not put your clipboard back.";

#[derive(Clone, Default)]
pub(super) struct RestoreReport(Rc<Cell<bool>>);

impl RestoreReport {
    pub fn same_tab(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn failed(&self) -> bool {
        self.0.get()
    }

    pub fn set_failed(&self, failed: bool) {
        self.0.set(failed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShowError {
    Unsaved,
    Other(&'static str),
}

struct Backup<T> {
    entries: Vec<T>,
    incomplete: bool,
}

impl<T> Backup<T> {
    fn new() -> Self {
        Self { entries: Vec::new(), incomplete: false }
    }

    fn keep(&mut self, copy: Option<T>) {
        if let Some(copy) = copy {
            self.entries.push(copy);
        } else {
            self.incomplete = true;
        }
    }

    fn for_send(self, allow_loss: bool) -> Result<Vec<T>, ShowError> {
        if self.incomplete && !allow_loss { Err(ShowError::Unsaved) } else { Ok(self.entries) }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RestorePoll {
    Idle,
    Wait(Instant),
    Done { failed: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Picture {
    format: Format,
    pub thumbnail: Option<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Format {
    id: u32,
    bytes: Arc<[u8]>,
}

impl Picture {
    pub fn bytes(&self) -> usize {
        self.format.bytes.len()
    }

    #[cfg(test)]
    pub fn sample(red: u8) -> Self {
        Self {
            format: Format { id: 8, bytes: Arc::from([red]) },
            thumbnail: Some(Thumbnail { rgba: vec![red, 0, 0, 255], w: 1, h: 1 }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Thumbnail {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

const MAX_DIM: u32 = 8192;
const MAX_PICTURE_BYTES: usize = 96 * 1024 * 1024;
pub(super) const MAX_DRAFT_BYTES: usize = 256 * 1024 * 1024;
pub(super) const MAX_PICTURES: usize = 20;
const PICTURE_SIZE: &str = "A pasted picture can use at most 96 MiB. Try copying a smaller picture.";
const PNG_DIMENSIONS: &str = "A pasted PNG can be at most 8192 pixels on either side. Try copying a smaller picture.";
pub(super) const DRAFT_SIZE: &str =
    "This draft can hold at most 256 MiB of pasted pictures. Remove a picture and try again.";
pub(super) const DRAFT_COUNT: &str = "This draft can hold at most 20 pasted pictures. Remove a picture and try again.";

pub(super) fn check_draft(pictures: impl Iterator<Item = usize>, added: usize) -> Result<(), &'static str> {
    let (count, bytes) = pictures.fold((0, 0), |(count, bytes), size| (count + 1, bytes + size));
    if count >= MAX_PICTURES {
        Err(DRAFT_COUNT)
    } else if bytes + added > MAX_DRAFT_BYTES {
        Err(DRAFT_SIZE)
    } else {
        Ok(())
    }
}

fn valid_dimensions(w: u32, h: u32) -> bool {
    w != 0 && h != 0 && w.max(h) <= MAX_DIM && u64::from(w) * u64::from(h) * 4 <= MAX_PICTURE_BYTES as u64
}

fn thumbnail(w: u32, h: u32, pixel: impl Fn(usize, usize) -> [u8; 4]) -> Option<Thumbnail> {
    if w == 0 || h == 0 || w.max(h) > MAX_DIM {
        return None;
    }
    let longest = w.max(h);
    let scale = 96.min(longest);
    let (tw, th) = ((w * scale / longest).max(1), (h * scale / longest).max(1));
    let mut rgba = Vec::with_capacity((tw * th * 4) as usize);
    for y in 0..th {
        for x in 0..tw {
            rgba.extend(pixel((x * w / tw) as usize, (y * h / th) as usize));
        }
    }
    Some(Thumbnail { rgba, w: tw, h: th })
}

struct Dib<'a> {
    w: u32,
    h: u32,
    pixels: &'a [u8],
    bottom_up: bool,
    alpha: bool,
    bpp: usize,
    stride: usize,
    srgb: bool,
}

impl Dib<'_> {
    fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let row = if self.bottom_up { self.h as usize - 1 - y } else { y };
        let at = row * self.stride + x * self.bpp;
        let p = self.pixels;
        [p[at + 2], p[at + 1], p[at], if self.alpha { p[at + 3] } else { 255 }]
    }

    fn thumbnail(&self) -> Option<Thumbnail> {
        thumbnail(self.w, self.h, |x, y| self.pixel(x, y))
    }
}

fn dib(data: &[u8]) -> Option<Dib<'_>> {
    let read = |at| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let header = read(0)? as usize;
    let width = read(4)?;
    let height = read(8)? as i32;
    let bits = read(12)?;
    let layout = read(16)?;
    let (w, h) = (width, height.unsigned_abs());
    if !matches!(header, 40 | 108 | 124)
        || !valid_dimensions(w, h)
        || !matches!(bits, 0x0018_0001 | 0x0020_0001)
        || read(32)? != 0
        || (header == 124 && read(116)? != 0)
    // An embedded colour profile can change the pixel data's offset.
    {
        return None;
    }
    let bpp = (bits >> 16) as usize / 8;
    let (offset, alpha) = match layout {
        0 => (header, false),
        3 if bpp == 4 && [read(40)?, read(44)?, read(48)?] == [0xff_0000, 0xff00, 0xff] => {
            (header.max(52), header > 40 && read(52)? == 0xff00_0000)
        }
        _ => return None,
    };
    let stride = (w as usize * bpp).next_multiple_of(4);
    let pixels = data.get(offset..offset + stride * h as usize)?;
    // Keep calibrated or profiled DIBs as DIBs rather than changing their colours.
    let srgb = header == 40 || matches!(read(56)?, 0x7352_4742 | 0x5769_6e20);
    Some(Dib { w, h, pixels, bottom_up: height > 0, alpha, bpp, stride, srgb })
}

fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    (data.get(..16)? == b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").then_some(())?;
    Some((
        u32::from_be_bytes(data.get(16..20)?.try_into().ok()?),
        u32::from_be_bytes(data.get(20..24)?.try_into().ok()?),
    ))
}

fn decode_png(data: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let (w, h) = png_dimensions(data)?;
    if !valid_dimensions(w, h) {
        return None;
    }
    // The toolkit's general preview decoder caps the side at 4096. The composer can handle
    // dual-screen pictures: enforce its own pixel budget both before and after decoding.
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let size = reader.output_buffer_size()?;
    if size > MAX_PICTURE_BYTES {
        return None;
    }
    let mut pixels = vec![0; size];
    let frame = reader.next_frame(&mut pixels).ok()?;
    if !valid_dimensions(frame.width, frame.height) || frame.bit_depth != png::BitDepth::Eight {
        return None;
    }
    pixels.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::Rgb => pixels.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        png::ColorType::Grayscale => pixels.into_iter().flat_map(|g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => pixels.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some((rgba, frame.width, frame.height))
}

fn png_thumbnail((pixels, w, h): (Vec<u8>, u32, u32)) -> Option<Thumbnail> {
    thumbnail(w, h, |x, y| {
        let at = (y * w as usize + x) * 4;
        pixels[at..at + 4].try_into().unwrap()
    })
}

/// Encode rows rather than allocating a second full-size pixel buffer. Keep the DIB if the
/// encoder cannot make it smaller, or it has a colour space we cannot carry over.
fn smaller_png(dib: &Dib<'_>, original: usize) -> Option<Vec<u8>> {
    use std::io::Write;
    if !dib.srgb {
        return None;
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, dib.w, dib.h);
    let channels = if dib.alpha { 4 } else { 3 };
    encoder.set_color(if dib.alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    let mut stream = writer.stream_writer().ok()?;
    let mut row = Vec::with_capacity(dib.w as usize * channels);
    for y in 0..dib.h as usize {
        row.clear();
        for x in 0..dib.w as usize {
            row.extend_from_slice(&dib.pixel(x, y)[..channels]);
        }
        stream.write_all(&row).ok()?;
    }
    stream.finish().ok()?;
    writer.finish().ok()?;
    (bytes.len() < original).then_some(bytes)
}

/// Windows synthesizes CF_BITMAP from a DIB, but not from a registered PNG format.
/// Materialize a DIB only for the handoff, without retaining it in the draft.
fn png_as_dib(data: &[u8]) -> Option<Vec<u8>> {
    let (mut pixels, w, h) = decode_png(data)?;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let mut header = [0; 124];
    for (at, value) in [
        (0, 124),
        (4, w),
        (8, (-(h as i32)) as u32),
        (12, 0x0020_0001),
        (16, 3),
        (20, pixels.len() as u32),
        (40, 0xff_0000),
        (44, 0xff00),
        (48, 0xff),
        (52, 0xff00_0000),
        (56, 0x7352_4742),
        (108, 4), // LCS_GM_IMAGES
    ] {
        header[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    pixels.splice(..0, header);
    Some(pixels)
}

#[cfg(not(windows))]
pub(super) struct Lease;

#[cfg(not(windows))]
impl Lease {
    pub fn start(_: RestoreReport, _: Option<super::super::Wake>) -> Result<Self, &'static str> {
        Err("Picture input is unavailable on this platform.")
    }

    pub fn show(&mut self, _: &Picture, _: bool) -> Result<(), ShowError> {
        unreachable!()
    }

    pub fn unchanged(&self) -> bool {
        false
    }
}

#[cfg(not(windows))]
pub(super) fn picture() -> Result<Option<Picture>, &'static str> {
    Ok(None)
}

#[cfg(not(windows))]
pub(super) fn restore_tick(_: Instant) -> (RestorePoll, Option<RestoreReport>) {
    (RestorePoll::Idle, None)
}

#[cfg(not(windows))]
pub(super) fn shutdown() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_thumbnail_uses_bottom_up_rows_and_checks_truncation() {
        let mut bytes = vec![0; 40];
        for (i, n) in [(0, 40_u32), (4, 1), (8, 2), (12, 0x0018_0001)] {
            bytes[i..i + 4].copy_from_slice(&n.to_le_bytes());
        }
        bytes.extend([255, 0, 0, 0, 0, 0, 255, 0]);
        let t = dib(&bytes).unwrap().thumbnail().unwrap();
        assert_eq!((t.w, t.h), (1, 2));
        assert_eq!(t.rgba, [255, 0, 0, 255, 0, 0, 255, 255]);
        assert!(dib(&bytes[..bytes.len() - 1]).is_none());
        assert!(decode_png(&[]).is_none());
    }

    #[test]
    fn a_dual_4k_dib_fits_and_can_be_kept_as_one_png() {
        let (w, h) = (7680u32, 2160u32);
        let size = (w * h * 4) as usize;
        assert!(valid_dimensions(w, h));
        assert!(size + 124 < MAX_PICTURE_BYTES);
        assert!(!valid_dimensions(8192, 8192));
        assert_eq!(check_draft([size; 2].into_iter(), size), Ok(()));
        assert_eq!(check_draft([MAX_DRAFT_BYTES].into_iter(), 1), Err(DRAFT_SIZE));
        assert_eq!(check_draft([1; 20].into_iter(), 1), Err(DRAFT_COUNT));

        // Exercise the same encoder/decoder on pixels wider than the toolkit's preview limit.
        // The height is small to keep this test quick; the check above covers the full byte budget.
        let pixels = vec![40; (w * 4 * 8) as usize];
        let src = Dib {
            w,
            h: 8,
            pixels: &pixels,
            bottom_up: false,
            alpha: true,
            bpp: 4,
            stride: (w * 4) as usize,
            srgb: true,
        };
        let encoded = smaller_png(&src, pixels.len()).unwrap();
        let roundtrip = png_as_dib(&encoded).unwrap();
        assert_eq!(&roundtrip[124..], &pixels);
        assert_eq!(dib(&roundtrip).unwrap().pixel(7679, 7), [40; 4]);
    }

    #[test]
    fn a_partial_backup_needs_consent_and_restores_the_formats_on_both_sides_of_a_failure() {
        let partial = || {
            let mut backup = Backup::new();
            backup.keep(Some(42));
            backup.keep(None);
            backup.keep(Some(71));
            backup
        };
        assert_eq!(partial().for_send(false), Err(ShowError::Unsaved));
        assert_eq!(partial().for_send(true), Ok(vec![42, 71]));
        assert_eq!(Backup::<u8>::new().for_send(false), Ok(vec![]));
    }
}
