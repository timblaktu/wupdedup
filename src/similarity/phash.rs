//! Perceptual hash of an image (plan 002 P13, similarity stage 1).
//!
//! A 64-bit pHash: the image is decoded with the `image` crate (pure-Rust
//! decoders only), turned the way its EXIF orientation says (so a photo
//! stored sideways with an "rotate 90" tag hashes like its upright copy),
//! reduced to 16x16 grey values, transformed with a 2-D DCT, and the 8x8
//! lowest frequencies are compared with their mean: one bit each
//! (`image_hasher` `HashAlg::Mean` + `preproc_dct()`). Two images are
//! compared by the Hamming distance of their hashes (differing bits).
//!
//! Hashes are only comparable when computed with the same algorithm,
//! sizes, resize filter and crate versions: that set is [`PROFILE`],
//! stored next to every hash. Change it whenever any of them changes.

use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageReader};
use image_hasher::{FilterType, HashAlg, Hasher, HasherConfig};
use std::io::Cursor;
use std::path::Path;
use std::sync::OnceLock;

/// The hash profile: algorithm, hash size, resize filter, crate versions.
/// Hashes of different profiles are never compared.
pub const PROFILE: &str = "phash-dct-mean-8x8-lanczos3/image_hasher-4.0.2/image-0.25";

/// Extensions (lowercase) of files the scan hashes: the formats the
/// enabled pure-Rust decoders read. Not HEIC/HEIF (needs C libheif), not
/// AVIF (needs C dav1d for decoding), not camera RAW (needs a RAW decoder).
pub const PHASH_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "png", "gif", "webp", "bmp", "tif", "tiff",
];

/// Files larger than this are not decoded (recorded as failed): a decoded
/// image of that size would need several GiB.
pub const MAX_IMAGE_BYTES: u64 = 256 * 1024 * 1024;

/// Whether a file of this name is hashed.
pub fn is_phash_name(name: &Path) -> bool {
    name.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PHASH_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// [`is_phash_name`] for a raw path or key (archive member keys too).
pub fn is_phash_key(key: &[u8]) -> bool {
    is_phash_name(Path::new(&*String::from_utf8_lossy(key)))
}

/// A 64-bit perceptual hash and the size of the oriented image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageHash {
    pub phash: u64,
    pub width: u32,
    pub height: u32,
}

/// The hash as 16 lowercase hex digits (how it is stored and shown).
pub fn to_hex(phash: u64) -> String {
    format!("{phash:016x}")
}

/// Parse [`to_hex`]'s form.
pub fn from_hex(text: &str) -> Option<u64> {
    (text.len() == 16)
        .then(|| u64::from_str_radix(text, 16).ok())
        .flatten()
}

/// Hamming distance: the number of differing bits.
pub fn distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

fn hasher() -> &'static Hasher<[u8; 8]> {
    static HASHER: OnceLock<Hasher<[u8; 8]>> = OnceLock::new();
    HASHER.get_or_init(|| {
        HasherConfig::with_bytes_type::<[u8; 8]>()
            .hash_size(8, 8)
            .hash_alg(HashAlg::Mean)
            .resize_filter(FilterType::Lanczos3)
            .preproc_dct()
            .to_hasher()
    })
}

/// Decode `bytes` (format guessed from the content) and apply its EXIF
/// orientation.
pub fn decode_oriented(bytes: &[u8]) -> Result<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("cannot read the image header")?;
    if reader.format().is_none() {
        bail!("not an image format this build decodes");
    }
    let mut decoder = reader.into_decoder().context("unsupported image")?;
    // A broken orientation tag must not lose the image: hash it as stored.
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).context("cannot decode the image")?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// The perceptual hash of a decoded, oriented image.
pub fn hash_image(img: &DynamicImage) -> ImageHash {
    let hash = hasher().hash_image(img);
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(hash.as_bytes());
    ImageHash {
        phash: u64::from_be_bytes(bytes),
        width: img.width(),
        height: img.height(),
    }
}

/// Decode, orient and hash the image in `bytes`.
pub fn hash_bytes(bytes: &[u8]) -> Result<ImageHash> {
    Ok(hash_image(&decode_oriented(bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::similarity::fixture;

    #[test]
    fn test_hex_round_trip_and_distance() {
        let h = 0x0123_4567_89ab_cdef;
        assert_eq!(to_hex(h), "0123456789abcdef");
        assert_eq!(from_hex(&to_hex(h)), Some(h));
        assert_eq!(from_hex("123"), None);
        assert_eq!(from_hex("zz23456789abcdef"), None);
        assert_eq!(distance(0, u64::MAX), 64);
        assert_eq!(distance(0b1011, 0b0001), 2);
    }

    #[test]
    fn test_names() {
        assert!(is_phash_name(Path::new("/a/IMG_1.JPG")));
        assert!(is_phash_name(Path::new("x.webp")));
        assert!(!is_phash_name(Path::new("x.heic")));
        assert!(!is_phash_name(Path::new("x.mov")));
        assert!(is_phash_key(b"/t.zip!/Takeout/a.png"));
    }

    #[test]
    fn test_hash_is_deterministic_and_reports_size() {
        let img = fixture::scene(0, 320, 240);
        let png = fixture::png(&img);
        let a = hash_bytes(&png).unwrap();
        let b = hash_bytes(&png).unwrap();
        assert_eq!(a, b);
        assert_eq!((a.width, a.height), (320, 240));
        assert_ne!(a.phash, 0);
    }

    /// The EXIF orientation is applied before hashing: pixels stored
    /// rotated with "rotate 90 CW to view" hash like the upright image.
    #[test]
    fn test_orientation_is_applied() {
        let img = fixture::scene(0, 320, 240);
        let upright = hash_bytes(&fixture::jpeg(&img, 95)).unwrap();
        let stored = img.rotate270();
        let tagged = fixture::with_orientation(&fixture::jpeg(&stored, 95), 6);
        let oriented = hash_bytes(&tagged).unwrap();
        assert_eq!((oriented.width, oriented.height), (320, 240));
        assert!(
            distance(upright.phash, oriented.phash) <= 2,
            "{}",
            distance(upright.phash, oriented.phash)
        );
        // Without the tag, the sideways pixels hash differently.
        let untagged = hash_bytes(&fixture::jpeg(&stored, 95)).unwrap();
        assert!(distance(upright.phash, untagged.phash) > 10);
    }

    #[test]
    fn test_non_images_fail() {
        assert!(hash_bytes(b"not an image").is_err());
        // A truncated JPEG.
        let jpeg = fixture::jpeg(&fixture::scene(1, 64, 64), 90);
        assert!(hash_bytes(&jpeg[..40]).is_err());
    }
}
