//! Generated test images (unit and integration tests): scenes with real
//! structure (a gradient, ellipses, bars), not flat colour, so perceptual
//! hashes behave as on photos. Each seed draws a different scene.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{DynamicImage, ImageEncoder, Rgb, RgbImage};

/// Small deterministic generator (SplitMix64), so scenes need no rand crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Scene `seed` drawn at `width` x `height`, in coordinates relative to the
/// image size (the same seed at another size is the same picture).
pub fn scene(seed: u64, width: u32, height: u32) -> DynamicImage {
    let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ 0x5EED);
    let angle = rng.unit() * std::f32::consts::TAU;
    let (gx, gy) = (angle.cos(), angle.sin());
    let base = [rng.unit(), rng.unit(), rng.unit()];
    struct Ellipse {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        color: [f32; 3],
    }
    let ellipses: Vec<Ellipse> = (0..6)
        .map(|_| Ellipse {
            cx: rng.unit(),
            cy: rng.unit(),
            rx: 0.05 + rng.unit() * 0.25,
            ry: 0.05 + rng.unit() * 0.25,
            color: [rng.unit(), rng.unit(), rng.unit()],
        })
        .collect();
    // Vertical bars: a mid-frequency pattern with a seeded period and phase.
    let period = 0.08 + rng.unit() * 0.2;
    let phase = rng.unit();
    let bars_left = rng.unit() * 0.5;

    let img = RgbImage::from_fn(width, height, |x, y| {
        let u = (x as f32 + 0.5) / width as f32;
        let v = (y as f32 + 0.5) / height as f32;
        let g = 0.5 + 0.5 * ((u - 0.5) * gx + (v - 0.5) * gy);
        let mut c = [base[0] * g, base[1] * g, base[2] * (1.0 - g)];
        if u > bars_left && u < bars_left + 0.4 && ((u / period + phase).fract() < 0.5) {
            c = [c[0] * 0.3, c[1] * 0.3, c[2] * 0.3];
        }
        for e in &ellipses {
            let dx = (u - e.cx) / e.rx;
            let dy = (v - e.cy) / e.ry;
            if dx * dx + dy * dy < 1.0 {
                c = e.color;
            }
        }
        Rgb(c.map(|ch| (ch.clamp(0.0, 1.0) * 255.0) as u8))
    });
    DynamicImage::ImageRgb8(img)
}

/// `img` encoded as JPEG at `quality` (1-100).
pub fn jpeg(img: &DynamicImage, quality: u8) -> Vec<u8> {
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("JPEG encoding of a generated image");
    out
}

/// `img` encoded as PNG.
pub fn png(img: &DynamicImage) -> Vec<u8> {
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("PNG encoding of a generated image");
    out
}

/// `jpeg` with an APP1 EXIF segment holding only the Orientation tag
/// (0x0112) set to `orientation` (1-8), inserted after SOI.
pub fn with_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "not a JPEG");
    let mut tiff = b"II\x2a\x00".to_vec();
    tiff.extend(8u32.to_le_bytes());
    tiff.extend(1u16.to_le_bytes());
    tiff.extend(0x0112u16.to_le_bytes());
    tiff.extend(3u16.to_le_bytes()); // SHORT
    tiff.extend(1u32.to_le_bytes());
    tiff.extend(orientation.to_le_bytes());
    tiff.extend([0, 0]);
    tiff.extend(0u32.to_le_bytes());
    let mut body = b"Exif\0\0".to_vec();
    body.extend(tiff);

    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend(((body.len() + 2) as u16).to_be_bytes());
    out.extend(body);
    out.extend(&jpeg[2..]);
    out
}

/// The center of `img` with `fraction` of the width and height cut away
/// (half on each side).
pub fn crop(img: &DynamicImage, fraction: f32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let cw = ((w as f32) * fraction / 2.0) as u32;
    let ch = ((h as f32) * fraction / 2.0) as u32;
    img.crop_imm(cw, ch, w - 2 * cw, h - 2 * ch)
}

/// `img` resized to `width` x `height` (Lanczos3, as an export would).
pub fn resize(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    img.resize_exact(width, height, image::imageops::FilterType::Lanczos3)
}
