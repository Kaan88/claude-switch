//! Each draft picture owns a snapshot, not a reference to a changing clipboard.

// Off Windows a picture is only read (`unix.rs`): the DIB, staging and restore parts are unused.
#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

pub(in crate::view) mod budget;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
mod windows;
pub(in crate::view) mod worker;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use unix::picture;
#[cfg(windows)]
pub(super) use windows::{Lease, PreparedPicture, picture, prepare, restore_tick, shutdown, text};

#[cfg(not(windows))]
pub(super) fn text(read_html: bool) -> Result<Option<String>, &'static str> {
    use mdshared_ui::platform;
    Ok(platform::clipboard_text()
        .filter(|text| !text.is_empty())
        .map(|text| if read_html { super::rich_paste::pasted(text, platform::clipboard_html) } else { text }))
}

#[cfg(windows)]
pub(crate) use windows::copy_text;
#[cfg(not(windows))]
pub(crate) fn copy_text(text: &str) -> Result<(), &'static str> {
    mdshared_ui::platform::set_clipboard_text(text).then_some(()).ok_or(COPY_FAILED)
}

const COPY_FAILED: &str = "The text could not be copied.";

pub(super) const BUSY: &str = "The clipboard is busy. Try again in a moment.";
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
pub(super) enum StartError {
    Busy,
    Other(&'static str),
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
pub(in crate::view) struct Picture {
    format: Arc<Format>,
    pub thumbnail: Option<Thumbnail>,
}

#[derive(Debug)]
struct Format {
    id: u32,
    bytes: Box<[u8]>,
    charge: Option<budget::Charge<'static>>,
}

impl PartialEq for Format {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.bytes == other.bytes
    }
}

impl Eq for Format {}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::view) struct LoadingPicture {
    pub(in crate::view) bytes: usize,
    pub(in crate::view) task: worker::Task<Picture>,
}

impl Picture {
    pub fn bytes(&self) -> usize {
        self.format.bytes.len()
    }

    /// The picture as PNG bytes: the clipboard's own PNG, or a DIB encoded again. `None` for a
    /// format Chat cannot read.
    pub fn to_png(&self) -> Option<Vec<u8>> {
        let data = &self.format.bytes;
        if png_dimensions(data).is_some() {
            return Some(data.to_vec());
        }
        encode_png(&dib(data)?)
    }

    #[cfg(test)]
    pub fn sample_dib() -> Self {
        let mut bytes = vec![0; 44];
        for (i, value) in [40u32, 1, 1, 0x0018_0001].iter().enumerate() {
            bytes[i * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[40..43].copy_from_slice(&[1, 2, 3]);
        Self {
            thumbnail: dib(&bytes).unwrap().thumbnail(),
            format: Arc::new(Format { id: 8, bytes: bytes.into(), charge: None }),
        }
    }

    #[cfg(test)]
    pub fn sample_png(red: u8) -> Self {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.write_header().unwrap().write_image_data(&[red, 0, 0]).unwrap();
        Self {
            format: Arc::new(Format { id: 8, bytes: bytes.into(), charge: None }),
            thumbnail: Some(Thumbnail { rgba: vec![red, 0, 0, 255], w: 1, h: 1 }),
        }
    }

    #[cfg(test)]
    pub fn sample(red: u8) -> Self {
        Self {
            format: Arc::new(Format { id: 8, bytes: Box::new([red]), charge: None }),
            thumbnail: Some(Thumbnail { rgba: vec![red, 0, 0, 255], w: 1, h: 1 }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::view) struct Thumbnail {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

pub(in crate::view) const MAX_DIM: u32 = 8192;
pub(in crate::view) const MAX_PICTURE_BYTES: usize = 96 * 1024 * 1024;
pub(in crate::view) const MAX_DRAFT_BYTES: usize = 256 * 1024 * 1024;
pub(in crate::view) const MAX_PICTURES: usize = 20;
pub(in crate::view) const PICTURE_SIZE: &str =
    "A pasted picture can use at most 96 MiB. Try copying a smaller picture.";
pub(in crate::view) const PICTURE_DIMENSIONS: &str =
    "A pasted picture can be at most 8192 pixels on either side. Try copying a smaller picture.";
pub(in crate::view) const DRAFT_SIZE: &str =
    "This draft can hold at most 256 MiB of pasted pictures. Remove a picture and try again.";
pub(in crate::view) const DRAFT_COUNT: &str =
    "This draft can hold at most 20 pasted pictures. Remove a picture and try again.";

pub(in crate::view) fn draft_room(pictures: impl Iterator<Item = usize>) -> Result<usize, &'static str> {
    let (count, bytes) = pictures.fold((0, 0), |(count, bytes), size| (count + 1, bytes + size));
    if count >= MAX_PICTURES { Err(DRAFT_COUNT) } else { Ok(MAX_DRAFT_BYTES.saturating_sub(bytes)) }
}

pub(in crate::view) fn valid_dimensions(w: u32, h: u32) -> bool {
    w != 0 && h != 0 && w.max(h) <= MAX_DIM && u64::from(w) * u64::from(h) * 4 <= MAX_PICTURE_BYTES as u64
}

pub(in crate::view) fn read_picture(
    room: usize,
    wake: Option<crate::view::Wake>,
) -> Result<Option<LoadingPicture>, &'static str> {
    picture(room, wake)
}

fn thumb_size(w: u32, h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || w.max(h) > MAX_DIM {
        return None;
    }
    let longest = w.max(h);
    let scale = 96.min(longest);
    Some(((w * scale / longest).max(1), (h * scale / longest).max(1)))
}

fn thumbnail(w: u32, h: u32, pixel: impl Fn(usize, usize) -> [u8; 4]) -> Option<Thumbnail> {
    let (tw, th) = thumb_size(w, h)?;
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

fn png_reader(data: &[u8]) -> Option<png::Reader<std::io::Cursor<&[u8]>>> {
    let (w, h) = png_dimensions(data)?;
    if !valid_dimensions(w, h) {
        return None;
    }
    // The toolkit's general preview decoder caps the side at 4096. The composer can handle
    // dual-screen pictures: enforce its own pixel budget both before and after decoding.
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.read_info().ok()
}

fn rgba(pixel: &[u8]) -> [u8; 4] {
    match *pixel {
        [r, g, b, a] => [r, g, b, a],
        [r, g, b] => [r, g, b, 255],
        [g, a] => [g, g, g, a],
        [g] => [g, g, g, 255],
        _ => unreachable!("PNG was normalized to one to four byte channels"),
    }
}

fn png_thumbnail(data: &[u8]) -> Option<Thumbnail> {
    let mut reader = png_reader(data)?;
    let (w, h) = reader.info().size();
    // Adam7 passes and animated first frames need reconstruction. This uncommon case still
    // uses only one full-size allocation, on the preview worker.
    if reader.info().interlaced || reader.info().animation_control.is_some() {
        drop(reader);
        let mut bitmap = vec![0; dib_size(data)?];
        png_into_dib(data, &mut bitmap)?;
        return dib(&bitmap)?.thumbnail();
    }
    let (color, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight || color == png::ColorType::Indexed {
        return None;
    }
    let channels = color.samples();
    let (tw, th) = thumb_size(w, h)?;
    let mut thumbnail = Thumbnail { w: tw, h: th, rgba: Vec::with_capacity((tw * th * 4) as usize) };
    let mut ty = 0;
    for y in 0..h {
        let row = reader.next_row().ok()??;
        if row.data().len() != w as usize * channels {
            return None;
        }
        if ty < th && ty * h / th == y {
            for x in 0..tw {
                let at = (x * w / tw) as usize * channels;
                thumbnail.rgba.extend(rgba(&row.data()[at..at + channels]));
            }
            ty += 1;
        }
    }
    reader.finish().ok()?;
    Some(thumbnail)
}

/// Encode rows rather than allocating a second full-size pixel buffer. Keep the DIB if the
/// encoder cannot make it smaller, or it has a colour space we cannot carry over.
fn smaller_png(dib: &Dib<'_>, original: usize) -> Option<Vec<u8>> {
    if !dib.srgb {
        return None;
    }
    encode_png(dib).filter(|bytes| bytes.len() < original)
}

fn encode_png(dib: &Dib<'_>) -> Option<Vec<u8>> {
    use std::io::Write;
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
    Some(bytes)
}

/// Windows synthesizes CF_BITMAP from a DIB, but not from a registered PNG format.
/// Materialize a DIB only for the handoff, without retaining it in the draft.
const DIB_HEADER: usize = 124;

fn dib_size(data: &[u8]) -> Option<usize> {
    let (w, h) = png_dimensions(data)?;
    valid_dimensions(w, h).then(|| DIB_HEADER + w as usize * h as usize * 4)
}

/// Decode at the final address, reserving the DIB header up front. For RGB and grayscale,
/// expand backwards into the rest of the same pixel block so no second image buffer is needed.
fn png_into_dib(data: &[u8], block: &mut [u8]) -> Option<()> {
    let mut reader = png_reader(data)?;
    if block.len() != dib_size(data)? {
        return None;
    }
    let (header, pixels) = block.split_at_mut(DIB_HEADER);
    let frame = reader.next_frame(pixels).ok()?;
    let (w, h) = (frame.width, frame.height);
    if frame.bit_depth != png::BitDepth::Eight || frame.color_type == png::ColorType::Indexed || !valid_dimensions(w, h)
    {
        return None;
    }
    let pixels_len = w as usize * h as usize * 4;
    if pixels_len > pixels.len() || pixels_len / 4 * frame.color_type.samples() > frame.buffer_size() {
        return None;
    }
    let channels = frame.color_type.samples();
    for index in (0..pixels_len / 4).rev() {
        let from = index * channels;
        let [r, g, b, a] = rgba(&pixels[from..from + channels]);
        pixels[index * 4..index * 4 + 4].copy_from_slice(&[b, g, r, a]);
    }
    header.fill(0);
    for (at, value) in [
        (0, 124),
        (4, w),
        (8, (-(h as i32)) as u32),
        (12, 0x0020_0001),
        (16, 3),
        (20, pixels_len as u32),
        (40, 0xff_0000),
        (44, 0xff00),
        (48, 0xff),
        (52, 0xff00_0000),
        (56, 0x7352_4742),
        (108, 4), // LCS_GM_IMAGES
    ] {
        header[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    Some(())
}

/// Off Windows a picture is staged as a file, not on the clipboard: the worker saves its PNG, and
/// the key that puts it on Claude Code's input is a bracketed paste of that file's path alone,
/// which Claude Code takes as `[Image #N]` (as it does a path dropped on the terminal). The
/// caption and Enter then follow the marker as on Windows. Nobody's clipboard is touched, so the
/// lease holds nothing and there is nothing to put back.
#[cfg(not(windows))]
pub(super) struct Lease;

#[cfg(not(windows))]
pub(super) struct PreparedPicture {
    paste: Vec<u8>,
}

/// A queued send no longer holds the clipboard permit. Charge its cached native block to
/// the draft budget so several tabs waiting for the prompt cannot keep unbounded copies.
pub(super) struct QueuedPicture {
    pub picture: PreparedPicture,
    _charge: budget::Charge<'static>,
}

impl QueuedPicture {
    pub fn keep(picture: PreparedPicture) -> Option<Self> {
        let charge = budget::DRAFT_PICTURES.reserve(picture.bytes())?;
        Some(Self { picture, _charge: charge })
    }
}

#[cfg(not(windows))]
impl PreparedPicture {
    fn bytes(&self) -> usize {
        self.paste.len()
    }

    /// The bytes that put this picture on Claude Code's input.
    pub(super) fn paste(&self) -> Option<&[u8]> {
        Some(&self.paste)
    }

    /// A prepared picture whose key is the one the demo answers with its marker, so the flow's
    /// tests read the same on every system.
    #[cfg(test)]
    pub fn sample() -> Self {
        Self { paste: b"\x1bv".to_vec() }
    }

    /// A picture prepared as saved at `path`.
    #[cfg(test)]
    pub fn pasted(path: &str) -> Self {
        prepare_with(&Picture::sample_png(1), |_| Ok(path.into())).ok().unwrap()
    }
}

#[cfg(not(windows))]
impl Lease {
    pub fn start(_: RestoreReport, _: Option<super::super::Wake>) -> Result<Self, StartError> {
        Ok(Self)
    }

    pub fn show(&mut self, _: PreparedPicture, _: bool) -> Result<(), ShowError> {
        Ok(())
    }

    pub fn unchanged(&self) -> bool {
        true
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn picture(_: usize, _: Option<crate::view::Wake>) -> Result<Option<LoadingPicture>, &'static str> {
    Ok(None)
}

#[cfg(not(windows))]
const NO_PICTURE_FILE: &str = "Chat couldn’t save a pasted picture as a file. Remove it or try again.";

#[cfg(not(windows))]
pub(super) fn prepare(
    picture: &Picture,
    wake: Option<crate::view::Wake>,
) -> Result<worker::Task<PreparedPicture>, &'static str> {
    let picture = picture.clone();
    worker::Task::start(worker::Lane::Handoff, wake, move || prepare_with(&picture, crate::view::attach::save_picture))
}

#[cfg(not(windows))]
fn prepare_with(
    picture: &Picture,
    save: impl FnOnce(&[u8]) -> std::io::Result<std::path::PathBuf>,
) -> Result<PreparedPicture, &'static str> {
    let png = picture.to_png().ok_or(NO_PICTURE_FILE)?;
    let path = save(&png).map_err(|_| NO_PICTURE_FILE)?;
    // A path the paste cannot carry (a quote, a control character) is never typed at all.
    let text = crate::view::attach::paths(std::slice::from_ref(&path));
    if text.is_empty() {
        return Err(NO_PICTURE_FILE);
    }
    Ok(PreparedPicture { paste: mdshared_term::input::encode_paste(&text, true) })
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

    #[cfg(not(windows))]
    #[test]
    fn off_windows_a_picture_is_staged_as_a_pasted_png_path() {
        let picture = Picture::sample_png(7);
        let saved = std::cell::RefCell::new(Vec::new());
        let prepared = prepare_with(&picture, |png| {
            saved.borrow_mut().push(png.to_vec());
            Ok("/run/user/1000/claude-switch-pictures/picture-1.png".into())
        })
        .unwrap();
        assert_eq!(*saved.borrow(), [picture.to_png().unwrap()]);
        assert_eq!(
            prepared.paste(),
            Some(&b"\x1b[200~/run/user/1000/claude-switch-pictures/picture-1.png\x1b[201~"[..])
        );
        // Nothing to put back: the lease never touches the clipboard.
        let mut lease = Lease::start(RestoreReport::default(), None).ok().unwrap();
        assert_eq!(lease.show(prepared, false), Ok(()));
        assert!(lease.unchanged());

        assert!(prepare_with(&picture, |_| Err(std::io::ErrorKind::Other.into())).is_err());
        assert!(prepare_with(&picture, |_| Ok("/tmp/a\"b.png".into())).is_err());
        assert!(prepare_with(&Picture::sample(1), |_| Ok("/tmp/p.png".into())).is_err());
    }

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
        assert!(png_reader(&[]).is_none());
    }

    #[test]
    fn a_dual_4k_dib_fits_and_can_be_kept_as_one_png() {
        let (w, h) = (7680u32, 2160u32);
        let size = (w * h * 4) as usize;
        assert!(valid_dimensions(w, h));
        assert!(size + 124 < MAX_PICTURE_BYTES);
        assert!(!valid_dimensions(8192, 8192));
        assert!(draft_room([size; 2].into_iter()).unwrap() >= size);
        assert_eq!(draft_room([MAX_DRAFT_BYTES].into_iter()), Ok(0));
        assert_eq!(draft_room([1; 20].into_iter()), Err(DRAFT_COUNT));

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
        let mut roundtrip = vec![0; dib_size(&encoded).unwrap()];
        png_into_dib(&encoded, &mut roundtrip).unwrap();
        assert_eq!(&roundtrip[124..], &pixels);
        assert_eq!(dib(&roundtrip).unwrap().pixel(7679, 7), [40; 4]);
        assert_eq!(png_thumbnail(&encoded).unwrap().rgba, vec![40; 96 * 4]);
    }

    #[test]
    fn a_png_expands_rgb_backwards_into_the_final_dib() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 1);
            encoder.set_color(png::ColorType::Rgb);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[1, 2, 3, 4, 5, 6]).unwrap();
        }
        let mut bitmap = vec![0; dib_size(&png).unwrap()];
        png_into_dib(&png, &mut bitmap).unwrap();
        assert_eq!(&bitmap[DIB_HEADER..], &[3, 2, 1, 255, 6, 5, 4, 255]);
        assert_eq!(png_thumbnail(&png).unwrap().rgba, [1, 2, 3, 255, 4, 5, 6, 255]);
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
