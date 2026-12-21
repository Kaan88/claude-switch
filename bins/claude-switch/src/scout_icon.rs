//! Pixel-exact "Scout" icon for the native agent: embedded 16/24/32 px PNG frames in dark and
//! light themes (`idle`, `reduced`, and an 8-frame 1.5 s working loop), blitted 1:1 on device
//! pixels with no smoothing.

use mdshared_ui::gfx::{Painter, Rect, Rgb};
use std::sync::OnceLock;

pub(crate) const WORK_FRAMES: usize = 8;

/// Which Scout frame to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// Resting idle mark.
    Idle,
    /// Single working mark used when the Animations setting is off (or in static rows).
    Reduced,
    /// Frame `0..8` of the 1.5 s working loop.
    Work(u8),
}

impl Frame {
    /// Working frame at normalised loop phase `0.0..1.0` (1.5 s cycle -> 8 frames).
    pub(crate) fn working(phase: f32) -> Self {
        let idx = ((phase.rem_euclid(1.0) * WORK_FRAMES as f32).floor() as usize) % WORK_FRAMES;
        Self::Work(idx as u8)
    }

    fn slot(self) -> usize {
        match self {
            Self::Idle => 0,
            Self::Reduced => 1,
            Self::Work(n) => 2 + (n as usize % WORK_FRAMES),
        }
    }
}

/// Asset pixel size chosen from the painter's DPI scale so 100%, 150%, and 200% each draw 1:1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Size {
    S16 = 0,
    S24 = 1,
    S32 = 2,
}

impl Size {
    pub(crate) fn for_scale(scale: f32) -> Self {
        if scale <= 1.25 {
            Self::S16
        } else if scale <= 1.75 {
            Self::S24
        } else {
            Self::S32
        }
    }

    #[cfg(test)]
    pub(crate) fn px(self) -> u32 {
        match self {
            Self::S16 => 16,
            Self::S24 => 24,
            Self::S32 => 32,
        }
    }
}

/// True when `surface` is dark enough to use the dark-theme Scout frames.
pub(crate) fn is_dark(surface: Rgb) -> bool {
    let [r, g, b] = surface;
    (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) < 128_000
}

pub(crate) struct Sprite {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

macro_rules! size_frames {
    ($theme:literal, $size:literal) => {
        [
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/idle.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/reduced.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-01.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-02.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-03.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-04.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-05.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-06.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-07.png")),
            include_bytes!(concat!("../assets/scout/", $theme, "/", $size, "/work-08.png")),
        ]
    };
}

const RAW: [[[&[u8]; 10]; 3]; 2] = [
    // 0: light
    [size_frames!("light", "16"), size_frames!("light", "24"), size_frames!("light", "32")],
    // 1: dark
    [size_frames!("dark", "16"), size_frames!("dark", "24"), size_frames!("dark", "32")],
];

static DECODED: [[[OnceLock<Sprite>; 10]; 3]; 2] = [
    [[const { OnceLock::new() }; 10], [const { OnceLock::new() }; 10], [const { OnceLock::new() }; 10]],
    [[const { OnceLock::new() }; 10], [const { OnceLock::new() }; 10], [const { OnceLock::new() }; 10]],
];

fn decode_png(bytes: &[u8]) -> Sprite {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("embedded Scout PNG header");
    let size = reader.output_buffer_size().expect("embedded Scout PNG buffer size");
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf).expect("embedded Scout PNG frame");
    let raw = &buf[..info.buffer_size()];
    let pixels = (info.width * info.height) as usize;
    let mut rgba = Vec::with_capacity(pixels * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        other => panic!("unexpected decoded Scout PNG color type: {other:?}"),
    }
    Sprite { width: info.width, height: info.height, rgba }
}

pub(crate) fn sprite(dark: bool, size: Size, frame: Frame) -> &'static Sprite {
    let t = usize::from(dark);
    let s = size as usize;
    let f = frame.slot();
    DECODED[t][s][f].get_or_init(|| decode_png(RAW[t][s][f]))
}

/// Blits the Scout frame pixel-exact (1:1 device pixels, centered in `r`, no interpolation).
pub(crate) fn draw(p: &mut Painter, r: Rect, surface: Rgb, frame: Frame) {
    let size = Size::for_scale(p.scale);
    let sprite = sprite(is_dark(surface), size, frame);
    let (l, t, right, bottom) = p.dev_rect(r);
    let x0 = l + ((right - l) - sprite.width as i32) / 2;
    let y0 = t + ((bottom - t) - sprite.height as i32) / 2;
    let w = sprite.width as usize;
    for row in 0..sprite.height as usize {
        let py = y0 + row as i32;
        let base = row * w * 4;
        for col in 0..w {
            let i = base + col * 4;
            let a = sprite.rgba[i + 3];
            if a == 0 {
                continue;
            }
            let px = x0 + col as i32;
            p.fill_dev(
                px,
                py,
                px + 1,
                py + 1,
                [sprite.rgba[i], sprite.rgba[i + 1], sprite.rgba[i + 2]],
                f32::from(a) / 255.0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    #[test]
    fn all_sixty_scout_frames_decode_at_exact_pixel_dimensions() {
        for dark in [false, true] {
            for size in [Size::S16, Size::S24, Size::S32] {
                let mut frames = vec![Frame::Idle, Frame::Reduced];
                frames.extend((0..WORK_FRAMES as u8).map(Frame::Work));
                for frame in frames {
                    let s = sprite(dark, size, frame);
                    assert_eq!(s.width, size.px());
                    assert_eq!(s.height, size.px());
                    assert_eq!(s.rgba.len(), (size.px() * size.px() * 4) as usize);
                    assert!(s.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0), "frame {frame:?} has visible pixels");
                }
            }
        }
    }

    #[test]
    fn scale_and_theme_selection_and_eight_frame_loop() {
        assert_eq!(Size::for_scale(1.0), Size::S16);
        assert_eq!(Size::for_scale(1.25), Size::S16);
        assert_eq!(Size::for_scale(1.5), Size::S24);
        assert_eq!(Size::for_scale(1.75), Size::S24);
        assert_eq!(Size::for_scale(2.0), Size::S32);

        assert!(is_dark([24, 24, 28]));
        assert!(!is_dark([245, 245, 248]));

        for i in 0..8u8 {
            let phase = (f32::from(i) + 0.1) / 8.0;
            assert_eq!(Frame::working(phase), Frame::Work(i));
        }
        // Distinct frames across the loop produce distinct pixels (`work-01` starts at the resting pose).
        let idle = &sprite(true, Size::S16, Frame::Idle).rgba;
        let reduced = &sprite(true, Size::S16, Frame::Reduced).rgba;
        let work0 = &sprite(true, Size::S16, Frame::Work(0)).rgba;
        let work2 = &sprite(true, Size::S16, Frame::Work(2)).rgba;
        let work5 = &sprite(true, Size::S16, Frame::Work(5)).rgba;
        assert_ne!(idle, reduced);
        assert_ne!(idle, work2);
        assert_ne!(work0, work2);
        assert_ne!(work2, work5);
    }

    #[test]
    fn draw_blits_pixel_exact_with_no_smoothing() {
        for (scale, size) in [(1.0_f32, Size::S16), (1.5, Size::S24), (2.0, Size::S32)] {
            let side = size.px();
            let mut gfx = Gfx::new();
            let mut bmp = Bitmap::new(side, side);
            let surface = [24, 24, 28];
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            p.fill_dev(0, 0, side as i32, side as i32, surface, 1.0);
            draw(&mut p, Rect::new(0.0, 0.0, 16.0, 16.0), surface, Frame::Work(2));

            let sp = sprite(true, size, Frame::Work(2));
            let mut checked_opaque = 0usize;
            for row in 0..side as usize {
                for col in 0..side as usize {
                    let i = (row * side as usize + col) * 4;
                    if sp.rgba[i + 3] == 255 {
                        // `Bitmap` stores pixels in BGRA order (`[b, g, r, a]`).
                        assert_eq!(
                            &bmp.pixels[i..i + 3],
                            &[sp.rgba[i + 2], sp.rgba[i + 1], sp.rgba[i]],
                            "opaque pixel ({col},{row}) at scale {scale} must match sprite byte-for-byte"
                        );
                        checked_opaque += 1;
                    }
                }
            }
            assert!(checked_opaque > 0, "checked opaque pixels at scale {scale}");
        }
    }
}
