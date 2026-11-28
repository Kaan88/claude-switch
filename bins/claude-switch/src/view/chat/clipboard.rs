//! Each draft picture owns a snapshot, not a reference to a changing clipboard.

use std::sync::Arc;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{Lease, picture};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Picture {
    formats: Vec<Format>,
    pub thumbnail: Option<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Format {
    id: u32,
    bytes: Arc<[u8]>,
}

impl Picture {
    pub fn bytes(&self) -> usize {
        self.formats.iter().map(|f| f.bytes.len()).sum()
    }

    #[cfg(test)]
    pub fn sample(red: u8) -> Self {
        Self {
            formats: vec![Format { id: 8, bytes: Arc::from([red]) }],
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
const MAX_BYTES: usize = 48 * 1024 * 1024;
pub(super) const MAX_DRAFT_BYTES: usize = 2 * MAX_BYTES;
pub(super) const MAX_PICTURES: usize = 20;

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

fn dib(data: &[u8]) -> Option<Thumbnail> {
    let read = |at| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let header = read(0)? as usize;
    let width = read(4)?;
    let height = read(8)? as i32;
    let bits = read(12)?;
    let layout = read(16)?;
    let (w, h) = (width, height.unsigned_abs());
    if !matches!(header, 40 | 108 | 124)
        || w == 0
        || h == 0
        || w.max(h) > MAX_DIM
        || !matches!(bits, 0x0018_0001 | 0x0020_0001)
        || read(32)? != 0
        || (header == 124 && read(116)? != 0)
    // Embedded colour profile; prefer the PNG fallback.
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
    thumbnail(w, h, |x, y| {
        let row = if height < 0 { y } else { h as usize - 1 - y };
        let at = row * stride + x * bpp;
        [pixels[at + 2], pixels[at + 1], pixels[at], if alpha { pixels[at + 3] } else { 255 }]
    })
}

fn png(data: &[u8]) -> Option<Thumbnail> {
    let (w, h) = (
        u32::from_be_bytes(data.get(16..20)?.try_into().ok()?),
        u32::from_be_bytes(data.get(20..24)?.try_into().ok()?),
    );
    if w.max(h) > MAX_DIM || u64::from(w) * u64::from(h) * 4 > MAX_BYTES as u64 {
        return None;
    }
    let (pixels, w, h) = mdshared_text::decode_png_rgba(data)?;
    thumbnail(w, h, |x, y| {
        let at = (y * w as usize + x) * 4;
        pixels[at..at + 4].try_into().unwrap()
    })
}

#[cfg(not(windows))]
pub(super) struct Lease;

#[cfg(not(windows))]
impl Lease {
    pub fn start() -> Result<Self, &'static str> {
        Err("Picture input is unavailable on this platform.")
    }

    pub fn show(&mut self, _: &Picture) -> Result<(), &'static str> {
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
        let t = dib(&bytes).unwrap();
        assert_eq!((t.w, t.h), (1, 2));
        assert_eq!(t.rgba, [255, 0, 0, 255, 0, 0, 255, 255]);
        assert!(dib(&bytes[..bytes.len() - 1]).is_none());
        assert!(png(&[]).is_none());
    }
}
