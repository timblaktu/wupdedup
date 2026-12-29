//! Capture metadata of photos and videos: when and with which camera a file
//! was shot (plan 002 P12, similarity stage 0).
//!
//! Read with `nom-exif` (pure Rust) during scans, only for files whose
//! extension is in [`CAPTURE_EXTENSIONS`], so scans of other files do no
//! extra work:
//! - images: EXIF `DateTimeOriginal` (wall clock as the camera recorded it),
//!   `SubSecTimeOriginal`, `OffsetTimeOriginal`, `Make`, `Model` and
//!   `BodySerialNumber` (tag 0xA431, not in nom-exif's tag enum, read by
//!   raw code from the Exif sub-IFD);
//! - videos (MOV/MP4/3GP...): the container's creation time (an instant,
//!   stored in UTC) and the QuickTime make/model when present.
//!
//! A [`Capture`] is stored per file in the index (`captures` table);
//! [`crate::similarity`] groups files that share one capture moment but
//! not their content.

use nom_exif::{ExifTag, IfdIndex, IfdKind, MediaKind, MediaParser, MediaSource, TrackInfoTag};
use std::cell::RefCell;
use std::path::Path;

#[doc(hidden)]
pub mod fixture;

/// Extensions (lowercase) whose files are parsed for capture metadata.
pub const CAPTURE_EXTENSIONS: &[&str] = &[
    // EXIF images: JPEG, HEIF/AVIF, TIFF-based RAW, CR3, RAF, PNG, WebP.
    "jpg", "jpeg", "jpe", "heic", "heif", "hif", "avif", "tif", "tiff", "dng", "cr2", "cr3", "nef",
    "nrw", "arw", "orf", "rw2", "raf", "pef", "srw", "png", "webp",
    // ISO base media / QuickTime videos.
    "mov", "mp4", "m4v", "3gp", "3g2",
];

/// Bytes of the start of a streamed file kept for parsing when the file
/// cannot be re-read with seeks (zip members). EXIF sits in the first
/// 64 KiB of a JPEG and usually near the start of a HEIC.
pub const CAPTURE_PREFIX_LEN: usize = 256 * 1024;

/// BodySerialNumber (EXIF 2.3), in the Exif sub-IFD.
const BODY_SERIAL_NUMBER: u16 = 0xA431;

/// Capture times before this year are treated as unset (a zeroed QuickTime
/// creation time reads as 1904, a reset camera clock as 1970 or 1980).
const MIN_YEAR: &str = "1981";

/// Whether a file of this name is parsed for capture metadata.
pub fn is_capture_name(name: &Path) -> bool {
    name.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| CAPTURE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Image (EXIF) or video (container) metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CaptureKind {
    Image,
    Video,
}

impl CaptureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureKind::Image => "image",
            CaptureKind::Video => "video",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "image" => Some(CaptureKind::Image),
            "video" => Some(CaptureKind::Video),
            _ => None,
        }
    }
}

/// When and with which camera a file was captured.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Capture {
    pub kind: CaptureKind,
    /// Images: `YYYY-MM-DDTHH:MM:SS`, the wall clock the camera recorded
    /// (EXIF has no zone unless `offset` is set). Videos:
    /// `YYYY-MM-DDTHH:MM:SSZ`, the creation instant in UTC.
    pub time: String,
    /// Sub-second digits (`SubSecTimeOriginal`), trailing zeros removed
    /// (`"120"` and `"12"` are the same moment; all zeros become `"0"`).
    pub subsec: Option<String>,
    /// `OffsetTimeOriginal` (`+02:00`), when recorded.
    pub offset: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
}

impl Capture {
    /// The capture moment: `time`, plus `.<subsec>` when present.
    pub fn moment(&self) -> String {
        match &self.subsec {
            Some(s) => format!("{}.{s}", self.time),
            None => self.time.clone(),
        }
    }

    /// Whether any camera field is set.
    pub fn has_camera(&self) -> bool {
        self.make.is_some() || self.model.is_some() || self.serial.is_some()
    }
}

/// Text field with surrounding whitespace and NULs removed; empty -> None.
fn clean(text: Option<&str>) -> Option<String> {
    let t = text?.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!t.is_empty()).then(|| t.to_string())
}

/// Sub-second digits normalized (see [`Capture::subsec`]); None unless the
/// value is all ASCII digits.
fn clean_subsec(text: Option<&str>) -> Option<String> {
    let t = clean(text)?;
    if !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = t.trim_end_matches('0');
    Some(if trimmed.is_empty() { "0" } else { trimmed }.to_string())
}

/// Whether a formatted time (`YYYY-...`) is late enough to be a real
/// capture time.
fn plausible(time: &str) -> bool {
    time.len() > 4 && time.is_char_boundary(4) && &time[..4] >= MIN_YEAR
}

thread_local! {
    /// One parser (and its buffer) per scan thread.
    static PARSER: RefCell<MediaParser> = RefCell::new(MediaParser::new());
}

fn from_exif(exif: &nom_exif::Exif) -> Option<Capture> {
    let text = |tag| exif.get(tag).and_then(|v| v.as_str());
    let time = exif
        .get(ExifTag::DateTimeOriginal)
        .and_then(|v| v.as_datetime())?
        .into_naive()
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    if !plausible(&time) {
        return None;
    }
    let serial = exif
        .get_by_code_in(IfdIndex::MAIN, IfdKind::Exif, BODY_SERIAL_NUMBER)
        .and_then(|v| v.as_str());
    Some(Capture {
        kind: CaptureKind::Image,
        time,
        subsec: clean_subsec(text(ExifTag::SubSecTimeOriginal)),
        offset: clean(text(ExifTag::OffsetTimeOriginal)),
        make: clean(text(ExifTag::Make)),
        model: clean(text(ExifTag::Model)),
        serial: clean(serial),
    })
}

fn from_track(track: &nom_exif::TrackInfo) -> Option<Capture> {
    let text = |tag| track.get(tag).and_then(|v| v.as_str());
    let time = track
        .get(TrackInfoTag::CreateDate)
        .and_then(|v| v.as_datetime())?;
    // Aware times (mvhd, QuickTime creationdate) compare as instants.
    let utc = match time.aware() {
        Some(t) => t.naive_utc(),
        None => time.into_naive(),
    }
    .format("%Y-%m-%dT%H:%M:%SZ")
    .to_string();
    if !plausible(&utc) {
        return None;
    }
    Some(Capture {
        kind: CaptureKind::Video,
        time: utc,
        subsec: None,
        offset: None,
        make: clean(text(TrackInfoTag::Make)),
        model: clean(text(TrackInfoTag::Model)),
        serial: None,
    })
}

fn parse<R: std::io::Read>(ms: MediaSource<R>) -> nom_exif::Result<Option<Capture>> {
    PARSER.with(|parser| {
        let mut parser = parser.borrow_mut();
        match ms.kind() {
            MediaKind::Image => {
                let exif: nom_exif::Exif = parser.parse_exif(ms)?.into();
                Ok(from_exif(&exif))
            }
            MediaKind::Track => Ok(from_track(&parser.parse_track(ms)?)),
        }
    })
}

/// Capture metadata of the file at `path`, read with seeks (only the
/// metadata boxes and segments are read, also for videos whose `moov` box
/// is at the end). None when the file has none or cannot be parsed.
pub fn read_file(path: &Path) -> Option<Capture> {
    let result = MediaSource::open(path).and_then(parse);
    match result {
        Ok(capture) => capture,
        Err(e) => {
            tracing::debug!("No capture metadata in {}: {e}", path.display());
            None
        }
    }
}

/// Capture metadata from the first bytes of a file (`bytes`, up to
/// [`CAPTURE_PREFIX_LEN`] of a streamed member). None when the metadata is
/// missing or lies beyond the prefix (a video's `moov` at the end, a HEIC
/// with its Exif item far into `mdat`).
pub fn read_bytes(bytes: Vec<u8>, name: &str) -> Option<Capture> {
    match MediaSource::from_memory(bytes).and_then(parse) {
        Ok(capture) => capture,
        Err(e) => {
            tracing::debug!("No capture metadata in {name}: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fixture::{ExifFields, jpeg};

    fn fields() -> ExifFields<'static> {
        ExifFields {
            make: Some("Canon"),
            model: Some("Canon EOS R6"),
            serial: Some("012345678901"),
            datetime: Some("2024:05:01 12:34:56"),
            subsec: Some("120"),
            offset: Some("+02:00"),
        }
    }

    #[test]
    fn test_reads_every_field_from_jpeg_bytes() {
        let c = read_bytes(jpeg(&fields(), b"pixels"), "a.jpg").unwrap();
        assert_eq!(
            c,
            Capture {
                kind: CaptureKind::Image,
                time: "2024-05-01T12:34:56".into(),
                subsec: Some("12".into()),
                offset: Some("+02:00".into()),
                make: Some("Canon".into()),
                model: Some("Canon EOS R6".into()),
                serial: Some("012345678901".into()),
            }
        );
        assert_eq!(c.moment(), "2024-05-01T12:34:56.12");
    }

    #[test]
    fn test_reads_jpeg_file_and_skips_files_without_exif() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.jpg");
        std::fs::write(&p, jpeg(&fields(), b"x")).unwrap();
        assert_eq!(
            read_file(&p).unwrap().serial.as_deref(),
            Some("012345678901")
        );

        let no_time = ExifFields {
            datetime: None,
            ..fields()
        };
        std::fs::write(&p, jpeg(&no_time, b"x")).unwrap();
        assert_eq!(read_file(&p), None);
        std::fs::write(&p, b"\xff\xd8\xff\xe0\x00\x10JFIF\x00no exif").unwrap();
        assert_eq!(read_file(&p), None);
        std::fs::write(&p, b"not an image").unwrap();
        assert_eq!(read_file(&p), None);
    }

    #[test]
    fn test_unset_clock_is_no_capture() {
        let reset = ExifFields {
            datetime: Some("1970:01:01 00:00:00"),
            ..fields()
        };
        assert_eq!(read_bytes(jpeg(&reset, b""), "a.jpg"), None);
    }

    #[test]
    fn test_field_normalization() {
        assert_eq!(clean(Some("  Canon\0\0")), Some("Canon".into()));
        assert_eq!(clean(Some(" \0")), None);
        assert_eq!(clean_subsec(Some("120")), Some("12".into()));
        assert_eq!(clean_subsec(Some("000")), Some("0".into()));
        assert_eq!(clean_subsec(Some("  ")), None);
        assert_eq!(clean_subsec(Some("1a")), None);
    }

    #[test]
    fn test_capture_names() {
        assert!(is_capture_name(Path::new("/a/IMG_1.JPG")));
        assert!(is_capture_name(Path::new("clip.mov")));
        assert!(!is_capture_name(Path::new("notes.txt")));
        assert!(!is_capture_name(Path::new("jpg")));
    }
}
