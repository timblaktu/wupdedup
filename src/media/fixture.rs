//! Tiny JPEG files with a hand-built EXIF segment, for tests (unit and
//! integration). Not a JPEG encoder: the file is SOI, an APP1 `Exif`
//! segment, a comment segment holding `payload` (stands in for the image
//! data, so two files with the same EXIF and different payloads have
//! different content) and EOI. Parsers that look for EXIF read it like a
//! camera JPEG.

/// EXIF fields to write; None leaves the tag out.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExifFields<'a> {
    pub make: Option<&'a str>,
    pub model: Option<&'a str>,
    /// BodySerialNumber (0xA431).
    pub serial: Option<&'a str>,
    /// DateTimeOriginal, EXIF form `YYYY:MM:DD HH:MM:SS`.
    pub datetime: Option<&'a str>,
    pub subsec: Option<&'a str>,
    pub offset: Option<&'a str>,
}

const ASCII: u16 = 2;
const LONG: u16 = 4;

/// One IFD entry: tag, type, count, and the value bytes (inline when they
/// fit in 4 bytes, else stored after the IFDs).
struct Field {
    tag: u16,
    kind: u16,
    count: u32,
    value: Vec<u8>,
}

fn ascii(tag: u16, text: &str) -> Field {
    let mut value = text.as_bytes().to_vec();
    value.push(0);
    Field {
        tag,
        kind: ASCII,
        count: value.len() as u32,
        value,
    }
}

fn ifd_len(n: usize) -> usize {
    2 + 12 * n + 4
}

/// Append `fields` (sorted by tag) as an IFD to `out`; values longer than
/// 4 bytes go to `data`, which will be placed at offset `data_at`.
fn write_ifd(out: &mut Vec<u8>, fields: &[Field], data: &mut Vec<u8>, data_at: usize) {
    out.extend((fields.len() as u16).to_le_bytes());
    for f in fields {
        out.extend(f.tag.to_le_bytes());
        out.extend(f.kind.to_le_bytes());
        out.extend(f.count.to_le_bytes());
        if f.value.len() <= 4 {
            let mut inline = f.value.clone();
            inline.resize(4, 0);
            out.extend(inline);
        } else {
            out.extend(((data_at + data.len()) as u32).to_le_bytes());
            data.extend(&f.value);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    out.extend(0u32.to_le_bytes());
}

/// The TIFF structure (little endian) of the APP1 segment.
fn tiff(e: &ExifFields<'_>) -> Vec<u8> {
    let mut ifd0: Vec<Field> = Vec::new();
    if let Some(v) = e.make {
        ifd0.push(ascii(0x010F, v));
    }
    if let Some(v) = e.model {
        ifd0.push(ascii(0x0110, v));
    }
    let mut exif: Vec<Field> = Vec::new();
    if let Some(v) = e.datetime {
        exif.push(ascii(0x9003, v));
    }
    if let Some(v) = e.offset {
        exif.push(ascii(0x9011, v));
    }
    if let Some(v) = e.subsec {
        exif.push(ascii(0x9291, v));
    }
    if let Some(v) = e.serial {
        exif.push(ascii(0xA431, v));
    }
    let ifd0_at = 8;
    let exif_at = ifd0_at + ifd_len(ifd0.len() + 1);
    let data_at = exif_at + ifd_len(exif.len());
    ifd0.push(Field {
        tag: 0x8769,
        kind: LONG,
        count: 1,
        value: (exif_at as u32).to_le_bytes().to_vec(),
    });

    let mut out = b"II\x2a\x00".to_vec();
    out.extend((ifd0_at as u32).to_le_bytes());
    let mut data = Vec::new();
    write_ifd(&mut out, &ifd0, &mut data, data_at);
    write_ifd(&mut out, &exif, &mut data, data_at);
    out.extend(data);
    out
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend([0xFF, marker]);
    out.extend(((body.len() + 2) as u16).to_be_bytes());
    out.extend(body);
}

/// A JPEG with `fields` in its EXIF and `payload` as its "image data".
pub fn jpeg(fields: &ExifFields<'_>, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend(tiff(fields));
    segment(&mut out, 0xE1, &app1);
    for chunk in payload.chunks(60_000) {
        segment(&mut out, 0xFE, chunk);
    }
    out.extend([0xFF, 0xD9]);
    out
}
