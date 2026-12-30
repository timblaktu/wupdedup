//! Zip archives as sources: Google Takeout parts and exporter zips.
//!
//! Two ways in, one kind (`archive`):
//! - a local zip, read by [`ArchiveSource`] with the pure-Rust `zip` crate:
//!   every member is hashed (BLAKE3 + MD5 + SHA-1, as local files) by
//!   streaming it out of the zip, never extracting it to disk; the CRC-32
//!   the zip stores is kept as a fourth digest (`crc32`, the one rclone's
//!   `:archive:` backend lists). Photos and videos also get their capture
//!   metadata ([`crate::media`]), parsed from the first
//!   [`media::CAPTURE_PREFIX_LEN`] bytes kept while hashing (no second
//!   read; metadata beyond that prefix, such as a video's `moov` box at the
//!   end, is not found);
//! - a zip in a cloud, listed by `RcloneSource` on `:archive:<remote path>`
//!   (rclone's archive backend; it lists CRC-32 only, so its members need a
//!   download before they can match by MD5).
//!
//! Index key of a local zip member: `<canonical zip path>!/<member name>`
//! (`/data/takeout-001.zip!/Takeout/Google Photos/2024/IMG_1.jpg`), the
//! `jar:` URL convention. The source knows its zip path and strips exactly
//! that prefix to find the member, so a `!/` inside the zip path or the
//! member name is never ambiguous. The scan root is `<zip path>!`, so a
//! rescan prunes only the members of that zip, and several zips (the parts
//! of one Takeout) can share one bucket. Keys of cloud zips are the full
//! rclone path, as for any rclone source:
//! `:archive:gdrive:Takeout/t.zip/Takeout/...`.
//!
//! Google Takeout writes a JSON sidecar next to each photo
//! (`IMG_1.jpg.json`, since 2024 `IMG_1.jpg.supplemental-metadata.json`,
//! truncated to 51 characters, `(1)` counters for same-named files). For a
//! local zip, a `.json` member whose object has `photoTakenTime` or
//! `creationTime` is a sidecar: it is not indexed; its content is attached
//! to the media member it describes as the entry's `meta`
//! (`{"sidecar": <member>, "takeout": <the sidecar object>}`). Cloud zips
//! cannot be read cheaply, so there sidecars are recognized by name only
//! ([`is_sidecar_name`]) and skipped, without metadata.
//!
//! Archives are read-only: [`Source::mutator`] is None, `plan` never makes a
//! group of kind `archive`, `apply` refuses any action on an archive member,
//! and duplicates across an archive and another source are report-only
//! (`DB::cross_source_groups`), like every cross-source match.
//!
//! [`Source::mutator`]: crate::storage::Source::mutator

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use tokio::io::{AsyncRead, ReadBuf};
use tracing::{debug, error, info, warn};
use zip::ZipArchive;

use crate::content;
use crate::db::path_bytes;
use crate::media;
use crate::storage::hash::{HashKind, LOCAL_HASHES, hash_all};
use crate::storage::{Caps, Entry, EntryStream, Provenance, Reader, Source};

/// Source kind of every archive source, local or through rclone.
pub const KIND: &str = "archive";

/// Prefix of an rclone path read through rclone's archive backend.
pub const RCLONE_PREFIX: &str = ":archive:";

/// Between the zip path and the member name in a local member's key.
pub const MEMBER_SEP: &str = "!/";

/// Entries buffered between the hashing threads and the scan loop.
const CHANNEL_DEPTH: usize = 1024;

/// Members hashed per zip reader: each rayon task opens the zip once.
const MEMBERS_PER_TASK: usize = 64;

/// Largest `.json` member read to check whether it is a Takeout sidecar.
const MAX_SIDECAR_BYTES: u64 = 1 << 20;

/// Read size when streaming a member out of [`ArchiveSource::open`].
const OPEN_CHUNK: usize = 1 << 16;

/// Whether an rclone path goes through rclone's archive backend.
pub fn is_rclone_archive(path: &str) -> bool {
    path.starts_with(RCLONE_PREFIX)
}

/// Whether `key` names a file inside an archive: an rclone `:archive:` path
/// or a local member key (`<...>.zip!/<member>`). A guard for `plan` and
/// `apply`, on top of the source kind: nothing inside an archive is acted
/// on.
pub fn is_member_key(key: &[u8]) -> bool {
    if key.starts_with(RCLONE_PREFIX.as_bytes()) {
        return true;
    }
    key.windows(4 + MEMBER_SEP.len())
        .any(|w| w[..4].eq_ignore_ascii_case(b".zip") && &w[4..] == MEMBER_SEP.as_bytes())
}

/// The key of `member` in the zip at `zip` (canonical).
pub fn member_key(zip: &Path, member: &str) -> Vec<u8> {
    let mut key = path_bytes(zip);
    key.extend_from_slice(MEMBER_SEP.as_bytes());
    key.extend_from_slice(member.as_bytes());
    key
}

/// The date in a Takeout zip's name, `takeout-20240115T101010Z-001.zip` ->
/// `2024-01-15`. `name` may be a path or an rclone path; only its last
/// component counts.
pub fn takeout_date_from_name(name: &str) -> Option<String> {
    let file = name.rsplit(['/', ':']).next()?;
    let lower = file.to_ascii_lowercase();
    let digits = lower.strip_prefix("takeout-")?.get(..8)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let date = jiff::civil::Date::new(
        digits[..4].parse().ok()?,
        digits[4..6].parse().ok()?,
        digits[6..].parse().ok()?,
    )
    .ok()?;
    Some(date.to_string())
}

/// The provenance of an archive's files. `label` is the configured
/// provenance (`takeout`, `takeout:<date>`, `exporter:<tool>`; default
/// `takeout`). A `takeout` label without a date gets the date from the
/// zip's `name` ([`takeout_date_from_name`]), else the UTC date of
/// `mtime()` (the zip's modification time), else none.
pub fn archive_provenance(
    label: Option<&str>,
    name: &str,
    mtime: impl FnOnce() -> Option<jiff::Timestamp>,
) -> Result<Provenance> {
    let provenance = match label {
        None => Provenance::Takeout(None),
        Some(text) => Provenance::parse(text).with_context(|| {
            format!("Unknown archive provenance {text:?}: use takeout, takeout:<date> or exporter:<tool>")
        })?,
    };
    Ok(match provenance {
        Provenance::Live => bail!("An archive cannot have provenance \"live\""),
        Provenance::Takeout(None) => {
            Provenance::Takeout(takeout_date_from_name(name).or_else(|| {
                mtime().map(|t| {
                    t.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                        .date()
                        .to_string()
                })
            }))
        }
        other => other,
    })
}

/// Media extensions Takeout writes sidecars for (lowercase).
const MEDIA_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "heic", "heif", "webp", "bmp", "tif", "tiff", "dng", "raw", "cr2",
    "cr3", "nef", "arw", "orf", "rw2", "raf", "mp4", "mov", "m4v", "3gp", "avi", "mkv", "mpg",
    "mpeg", "wmv", "mts", "m2ts",
];

/// `dir/` (with its slash, or empty) and the file name of a member name.
fn split_dir(member: &str) -> (&str, &str) {
    match member.rfind('/') {
        Some(i) => (&member[..=i], &member[i + 1..]),
        None => ("", member),
    }
}

/// `name` without a case-insensitive `suffix`.
fn strip_suffix_ci<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = name.len().checked_sub(suffix.len())?;
    (name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(suffix)).then(|| &name[..cut])
}

/// `stem` without a trailing `(N)` counter, and the counter's digits.
fn split_counter(stem: &str) -> (&str, Option<&str>) {
    if let Some(inner) = stem.strip_suffix(')')
        && let Some(open) = inner.rfind('(')
    {
        let digits = &inner[open + 1..];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return (&inner[..open], Some(digits));
        }
    }
    (stem, None)
}

/// The media file name a Takeout sidecar file name points to, and its
/// `(N)` counter: `IMG.jpg.json`, `IMG.jpg.supplemental-metadata.json`,
/// `IMG.jpg.supplemental-met.json` (truncated) -> `IMG.jpg`;
/// `IMG.jpg(1).json`, `IMG.jpg.supplemental-metadata(1).json` -> `IMG.jpg`
/// with counter `1` (the media file is `IMG(1).jpg`). None when the name
/// does not end in `.json`.
fn sidecar_base(file_name: &str) -> Option<(&str, Option<&str>)> {
    let stem = strip_suffix_ci(file_name, ".json")?;
    let (stem, counter) = split_counter(stem);
    let stem = match stem.rfind('.') {
        Some(i) if i > 0 && is_supplemental(&stem[i + 1..]) => &stem[..i],
        _ => stem,
    };
    Some((stem, counter))
}

/// `text` is `supplemental-metadata` or a truncation of it (at least `s`).
fn is_supplemental(text: &str) -> bool {
    !text.is_empty() && "supplemental-metadata".starts_with(&text.to_ascii_lowercase())
}

/// `name` with a `(N)` counter before its extension: `IMG.jpg` -> `IMG(1).jpg`.
fn with_counter(name: &str, counter: Option<&str>) -> String {
    match counter {
        None => name.to_string(),
        Some(n) => match name.rfind('.') {
            Some(i) if i > 0 => format!("{}({n}){}", &name[..i], &name[i..]),
            _ => format!("{name}({n})"),
        },
    }
}

/// Whether a member name looks like a Takeout sidecar, by name alone (for
/// archives whose content cannot be read cheaply): `<media>.json` with a
/// media extension, or a `.supplemental-metadata` sidecar (also truncated
/// or with a counter). Names Takeout truncated past the media extension
/// are not recognized and are indexed as ordinary files.
pub fn is_sidecar_name(member: &str) -> bool {
    let (_, file) = split_dir(member);
    let Some(stem) = strip_suffix_ci(file, ".json") else {
        return false;
    };
    let (stem, _) = split_counter(stem);
    match stem.rfind('.') {
        Some(i) if i > 0 => {
            let ext = &stem[i + 1..];
            is_supplemental(ext) || MEDIA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
        }
        _ => false,
    }
}

/// Whether a parsed JSON member is a Takeout photo/video sidecar.
fn is_takeout_sidecar(value: &serde_json::Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.contains_key("photoTakenTime") || o.contains_key("creationTime"))
}

/// The media members a sidecar describes, among `media` (member names of
/// the zip that are not sidecars). Tried in order: the name the sidecar's
/// file name points to (with its `(N)` counter), the sidecar's `title`
/// (the original file name), then the only media file in the same
/// directory whose name starts with the (truncated) base name. The match's
/// `-edited` variant (`IMG-edited.jpg`, which Takeout gives no sidecar of
/// its own) gets the same metadata.
fn sidecar_targets(sidecar: &str, title: Option<&str>, media: &HashSet<&str>) -> Vec<String> {
    let (dir, file) = split_dir(sidecar);
    let Some((base, counter)) = sidecar_base(file) else {
        return Vec::new();
    };
    let mut candidates = vec![format!("{dir}{}", with_counter(base, counter))];
    if let Some(title) = title.filter(|t| !t.is_empty() && !t.contains('/')) {
        candidates.push(format!("{dir}{}", with_counter(title, counter)));
    }
    let mut found = candidates.into_iter().find(|c| media.contains(c.as_str()));
    if found.is_none() && counter.is_none() && !base.is_empty() {
        let prefix = format!("{dir}{base}");
        let mut matches = media
            .iter()
            .filter(|m| m.starts_with(&prefix) && split_dir(m).0 == dir);
        if let (Some(only), None) = (matches.next(), matches.next()) {
            found = Some(only.to_string());
        }
    }
    let Some(primary) = found else {
        return Vec::new();
    };
    let mut targets = vec![primary.clone()];
    let (pdir, pfile) = split_dir(&primary);
    let edited = match pfile.rfind('.') {
        Some(i) if i > 0 => format!("{pdir}{}-edited{}", &pfile[..i], &pfile[i..]),
        _ => format!("{primary}-edited"),
    };
    if media.contains(edited.as_str()) {
        targets.push(edited);
    }
    targets
}

/// The capture time in an entry's `meta` (Takeout `photoTakenTime`, Unix
/// seconds as text).
pub fn takeout_taken_time(meta: &str) -> Option<jiff::Timestamp> {
    let value: serde_json::Value = serde_json::from_str(meta).ok()?;
    let ts = value.pointer("/takeout/photoTakenTime/timestamp")?;
    let secs = match ts {
        serde_json::Value::String(s) => s.parse().ok()?,
        other => other.as_i64()?,
    };
    jiff::Timestamp::from_second(secs).ok()
}

/// A zip member's DOS modification time, read as UTC (zip stores local
/// time without a zone; the time is evidence only, never verified).
fn member_mtime(file: &zip::read::ZipFile<'_, File>) -> Option<jiff::Timestamp> {
    let dt: jiff::civil::DateTime = file.last_modified()?.try_into().ok()?;
    dt.to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .ok()
        .map(|z| z.timestamp())
}

/// A reader that keeps the first `keep` bytes read through it: at least
/// [`content::HEAD_LEN`] for type detection, [`media::CAPTURE_PREFIX_LEN`]
/// for photos and videos, whose capture metadata is parsed from them.
struct HeadReader<R> {
    inner: R,
    head: Vec<u8>,
    keep: usize,
}

impl<R: Read> Read for HeadReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let room = self.keep.saturating_sub(self.head.len());
        self.head.extend_from_slice(&buf[..n.min(room)]);
        Ok(n)
    }
}

/// A media member to hash, found in the first pass.
struct Member {
    index: usize,
    name: String,
    meta: Option<String>,
}

/// One zip file as a source. Read-only: no [`crate::storage::Mutator`].
#[derive(Debug, Clone)]
pub struct ArchiveSource {
    name: String,
    /// Canonical path of the zip.
    zip: PathBuf,
    /// `<zip>!`: the prefix of every key, as the scan root.
    root: PathBuf,
    provenance: Provenance,
}

impl ArchiveSource {
    /// Source `name` over the zip at `zip` (canonicalized). Provenance:
    /// `takeout` with the date from the zip's name or mtime
    /// ([`archive_provenance`]); [`ArchiveSource::with_provenance`] changes
    /// it.
    pub fn new(name: impl Into<String>, zip: impl AsRef<Path>) -> Result<Self> {
        let zip = zip.as_ref();
        let canonical = fs::canonicalize(zip)
            .with_context(|| format!("Failed to resolve archive {}", zip.display()))?;
        if !canonical.is_file() {
            bail!("Archive {} is not a file", canonical.display());
        }
        let mut root = OsString::from(canonical.as_os_str());
        root.push("!");
        let provenance = Self::default_provenance(&canonical, None)?;
        Ok(Self {
            name: name.into(),
            root: PathBuf::from(root),
            zip: canonical,
            provenance,
        })
    }

    /// The provenance for `label` (see [`archive_provenance`]) of the zip at
    /// `zip`.
    fn default_provenance(zip: &Path, label: Option<&str>) -> Result<Provenance> {
        archive_provenance(label, &zip.to_string_lossy(), || {
            fs::metadata(zip)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| jiff::Timestamp::try_from(t).ok())
        })
    }

    /// Builder: the provenance of every member, from a configured label
    /// (`takeout`, `takeout:<date>`, `exporter:<tool>`); a `takeout` label
    /// without a date gets the zip's date.
    pub fn with_label(mut self, label: Option<&str>) -> Result<Self> {
        self.provenance = Self::default_provenance(&self.zip, label)?;
        Ok(self)
    }

    /// Builder: tag every member with `provenance`.
    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// The canonical zip path.
    pub fn zip(&self) -> &Path {
        &self.zip
    }

    pub fn provenance(&self) -> &Provenance {
        &self.provenance
    }

    /// The member name of `key`, a key of this source.
    fn member<'k>(&self, key: &'k [u8]) -> Result<&'k str> {
        let mut prefix = path_bytes(&self.zip);
        prefix.extend_from_slice(MEMBER_SEP.as_bytes());
        let rest = key.strip_prefix(prefix.as_slice()).with_context(|| {
            format!(
                "{} is not a member of {}",
                String::from_utf8_lossy(key),
                self.zip.display()
            )
        })?;
        std::str::from_utf8(rest).context("zip member names are UTF-8")
    }

    fn open_zip(zip: &Path) -> Result<ZipArchive<File>> {
        let file = File::open(zip).with_context(|| format!("Failed to open {}", zip.display()))?;
        ZipArchive::new(file).with_context(|| format!("{} is not a readable zip", zip.display()))
    }

    /// First pass: the media members to hash, with their sidecar metadata.
    /// Fails only when the zip itself cannot be read.
    fn members(zip: &Path) -> Result<Vec<Member>> {
        let mut archive = Self::open_zip(zip)?;
        let mut files: Vec<(usize, String)> = Vec::new();
        let mut sidecars: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let mut seen = HashSet::new();
        let (mut skipped, mut duplicate_names) = (0usize, 0usize);
        for index in 0..archive.len() {
            let mut file = match archive.by_index(index) {
                Ok(f) => f,
                Err(e) => {
                    error!("{}: cannot read member #{index}: {e}", zip.display());
                    skipped += 1;
                    continue;
                }
            };
            if file.is_dir() {
                continue;
            }
            let name = match file.name() {
                Ok(n) => n.trim_start_matches('/').to_string(),
                Err(e) => {
                    error!(
                        "{}: member #{index} has an unreadable name: {e}",
                        zip.display()
                    );
                    skipped += 1;
                    continue;
                }
            };
            if file.is_symlink() {
                debug!("{}: skipping symlink {name}", zip.display());
                skipped += 1;
                continue;
            }
            if !seen.insert(name.clone()) {
                warn!(
                    "{}: member {name} appears twice; indexing the first",
                    zip.display()
                );
                duplicate_names += 1;
                continue;
            }
            if strip_suffix_ci(&name, ".json").is_some() && file.size() <= MAX_SIDECAR_BYTES {
                let mut text = Vec::new();
                if file.read_to_end(&mut text).is_ok()
                    && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&text)
                    && is_takeout_sidecar(&value)
                {
                    sidecars.insert(name, value);
                    continue;
                }
            }
            files.push((index, name));
        }

        // Attach each sidecar to the media it describes; the first sidecar
        // (by name) wins when two describe one file.
        let media: HashSet<&str> = files.iter().map(|(_, n)| n.as_str()).collect();
        let mut meta: HashMap<String, String> = HashMap::new();
        let mut unmatched = 0usize;
        for (sidecar, value) in &sidecars {
            let title = value.get("title").and_then(|t| t.as_str());
            let targets = sidecar_targets(sidecar, title, &media);
            if targets.is_empty() {
                debug!("{}: sidecar {sidecar} matches no media file", zip.display());
                unmatched += 1;
            }
            let text = serde_json::json!({ "sidecar": sidecar, "takeout": value }).to_string();
            for target in targets {
                meta.entry(target).or_insert_with(|| text.clone());
            }
        }
        info!(
            "{}: {} files, {} Takeout sidecars ({} without a media file), {} skipped, {} duplicate names",
            zip.display(),
            files.len(),
            sidecars.len(),
            unmatched,
            skipped,
            duplicate_names
        );
        Ok(files
            .into_iter()
            .map(|(index, name)| Member {
                index,
                meta: meta.remove(&name),
                name,
            })
            .collect())
    }

    /// The entry of one media member, hashed by streaming it.
    fn member_entry(&self, archive: &mut ZipArchive<File>, member: &Member) -> Result<Entry> {
        let file = archive.by_index(member.index)?;
        let mtime = member_mtime(&file);
        let crc32 = file.crc32();
        let size = file.size();
        let is_media = media::is_capture_name(Path::new(&member.name));
        let keep = if is_media {
            media::CAPTURE_PREFIX_LEN
        } else {
            content::HEAD_LEN
        };
        // Reading to the end also checks the member's CRC-32.
        let mut reader = HeadReader {
            inner: file,
            head: Vec::with_capacity(keep.min(size as usize)),
            keep,
        };
        let mut hashes = hash_all(&mut reader)?;
        hashes.insert(HashKind::Other("crc32".into()), format!("{crc32:08x}"));
        let mut entry = Entry::new(&self.name, member_key(&self.zip, &member.name), size);
        entry.mtime = mtime;
        entry.hashes = hashes;
        let head = reader.head;
        entry.mime = Some(content::type_of(
            &head[..head.len().min(content::HEAD_LEN)],
            Path::new(&member.name),
        ));
        entry.provenance = self.provenance.clone();
        entry.meta = member.meta.clone();
        if is_media {
            entry.capture = media::read_bytes(head, &member.name);
        }
        Ok(entry)
    }

    /// List the zip and send one entry per media member. Runs on its own
    /// thread; members are hashed in parallel, each rayon task with its own
    /// zip reader.
    fn produce(&self, tx: tokio::sync::mpsc::Sender<Result<Entry>>) {
        info!("Scanning archive {}", self.zip.display());
        let members = match Self::members(&self.zip) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        };
        // A send fails only when the scan loop dropped the stream; stop then.
        let _ = members.par_chunks(MEMBERS_PER_TASK).try_for_each(|chunk| {
            let mut archive = match Self::open_zip(&self.zip) {
                Ok(a) => a,
                Err(e) => {
                    // The zip changed or vanished mid-scan: the listing is
                    // incomplete.
                    let _ = tx.blocking_send(Err(e));
                    return Err(());
                }
            };
            for member in chunk {
                match self.member_entry(&mut archive, member) {
                    Ok(entry) => tx.blocking_send(Ok(entry)).map_err(|_| ())?,
                    Err(e) => error!(
                        "Failed to read {} in {}: {e:#}",
                        member.name,
                        self.zip.display()
                    ),
                }
            }
            Ok(())
        });
    }

    /// Stream `member` of `zip` into `tx` in chunks; `opened` says whether
    /// the member could be opened.
    fn stream_member(
        zip: &Path,
        member: &str,
        opened: tokio::sync::oneshot::Sender<Result<()>>,
        tx: tokio::sync::mpsc::Sender<io::Result<Vec<u8>>>,
    ) {
        let mut archive = match Self::open_zip(zip) {
            Ok(a) => a,
            Err(e) => {
                let _ = opened.send(Err(e));
                return;
            }
        };
        let mut file = match archive.by_name(member) {
            Ok(f) => f,
            Err(e) => {
                let _ = opened.send(
                    Err(e).with_context(|| format!("No member {member} in {}", zip.display())),
                );
                return;
            }
        };
        if opened.send(Ok(())).is_err() {
            return;
        }
        loop {
            let mut chunk = vec![0u8; OPEN_CHUNK];
            match file.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => {
                    chunk.truncate(n);
                    if tx.blocking_send(Ok(chunk)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
    }
}

/// Content of a zip member, received in chunks from the thread that
/// decompresses it.
struct ChannelReader {
    rx: tokio::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    chunk: Vec<u8>,
    pos: usize,
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if self.pos < self.chunk.len() {
                let n = buf.remaining().min(self.chunk.len() - self.pos);
                let pos = self.pos;
                buf.put_slice(&self.chunk[pos..pos + n]);
                self.pos += n;
                return Poll::Ready(Ok(()));
            }
            match std::task::ready!(self.rx.poll_recv(cx)) {
                Some(Ok(chunk)) => {
                    self.chunk = chunk;
                    self.pos = 0;
                }
                Some(Err(e)) => return Poll::Ready(Err(e)),
                None => return Poll::Ready(Ok(())),
            }
        }
    }
}

#[async_trait]
impl Source for ArchiveSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn caps(&self) -> Caps {
        let mut hashes = LOCAL_HASHES.to_vec();
        hashes.push(HashKind::Other("crc32".into()));
        Caps {
            hashes,
            can_open: true,
            can_mutate: false,
            // Keys are not filesystem paths: the local safety gate must
            // never stat them.
            local_paths: false,
        }
    }

    fn scan_root(&self) -> Option<&Path> {
        Some(&self.root)
    }

    fn list(&self) -> EntryStream<'_> {
        let (tx, rx) = tokio::sync::mpsc::channel(CHANNEL_DEPTH);
        let this = self.clone();
        // A plain thread, as LocalSource: no runtime needed.
        let spawned = std::thread::Builder::new()
            .name("archive-scan".into())
            .spawn(move || this.produce(tx));
        if let Err(e) = spawned {
            let err = anyhow::Error::new(e).context("Failed to start the archive scan thread");
            return futures_util::stream::iter([Err(err)]).boxed();
        }
        futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
        .boxed()
    }

    async fn open(&self, path: &[u8]) -> Result<Reader> {
        let member = self.member(path)?.to_string();
        let zip = self.zip.clone();
        let (opened_tx, opened_rx) = tokio::sync::oneshot::channel();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        std::thread::Builder::new()
            .name("archive-open".into())
            .spawn(move || Self::stream_member(&zip, &member, opened_tx, tx))
            .context("Failed to start the archive reader thread")?;
        opened_rx
            .await
            .context("archive reader thread ended early")??;
        Ok(Box::pin(ChannelReader {
            rx,
            chunk: Vec::new(),
            pos: 0,
        }))
    }

    /// Members are streamed from the local zip (one reopen per member).
    fn phash_images(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_takeout_date_from_name() {
        assert_eq!(
            takeout_date_from_name("/data/takeout-20240115T101010Z-001.zip").as_deref(),
            Some("2024-01-15")
        );
        assert_eq!(
            takeout_date_from_name(":archive:gdrive:Takeout/Takeout-20231231T000000Z-002.zip")
                .as_deref(),
            Some("2023-12-31")
        );
        assert_eq!(takeout_date_from_name("/data/takeout-2024.zip"), None);
        assert_eq!(takeout_date_from_name("/data/takeout-20241399T.zip"), None);
        assert_eq!(takeout_date_from_name("/data/photos-20240115.zip"), None);
    }

    #[test]
    fn test_archive_provenance_labels_and_dates() {
        let mtime = || Some(jiff::Timestamp::from_second(1_700_000_000).unwrap());
        let p = |label, name| archive_provenance(label, name, mtime).unwrap();
        assert_eq!(
            p(None, "takeout-20240115T1-001.zip"),
            Provenance::Takeout(Some("2024-01-15".into()))
        );
        // No date in the name: the zip's mtime (2023-11-14 UTC).
        assert_eq!(
            p(None, "export.zip"),
            Provenance::Takeout(Some("2023-11-14".into()))
        );
        assert_eq!(
            p(Some("takeout"), "takeout-20240115T1-001.zip"),
            Provenance::Takeout(Some("2024-01-15".into()))
        );
        assert_eq!(
            p(Some("takeout:2020-01-01"), "takeout-20240115T1-001.zip"),
            Provenance::Takeout(Some("2020-01-01".into()))
        );
        assert_eq!(
            p(Some("exporter:osxphotos"), "x.zip"),
            Provenance::Exporter("osxphotos".into())
        );
        assert_eq!(
            archive_provenance(None, "x.zip", || None).unwrap(),
            Provenance::Takeout(None)
        );
        assert!(archive_provenance(Some("live"), "x.zip", mtime).is_err());
        assert!(archive_provenance(Some("bogus"), "x.zip", mtime).is_err());
    }

    #[test]
    fn test_member_keys() {
        let key = member_key(Path::new("/d/t.zip"), "Takeout/a.jpg");
        assert_eq!(key, b"/d/t.zip!/Takeout/a.jpg");
        assert!(is_member_key(&key));
        assert!(is_member_key(b"/d/T.ZIP!/a"));
        assert!(is_member_key(b":archive:gdrive:t.zip/a.jpg"));
        assert!(!is_member_key(b"/photos/wow!/a.jpg"));
        assert!(!is_member_key(b"/photos/t.zip"));
        assert!(!is_member_key(b"gdrive:Takeout/t.zip"));
    }

    #[test]
    fn test_sidecar_names() {
        for name in [
            "Takeout/Google Photos/2024/IMG_1.jpg.json",
            "IMG_1.JPG.json",
            "IMG_1.jpg(1).json",
            "IMG_1.jpg.supplemental-metadata.json",
            "IMG_1.jpg.supplemental-metadata(2).json",
            "a_long_name.jpg.supplemental-me.json",
            "VID.mp4.json",
        ] {
            assert!(is_sidecar_name(name), "{name}");
        }
        for name in [
            "Takeout/Google Photos/2024/metadata.json",
            "notes.txt.json",
            "IMG_1.jpg",
            "settings.json",
            ".json",
        ] {
            assert!(!is_sidecar_name(name), "{name}");
        }
    }

    #[test]
    fn test_sidecar_targets() {
        let media: HashSet<&str> = [
            "A/IMG_1.jpg",
            "A/IMG_1-edited.jpg",
            "A/IMG_1(1).jpg",
            "A/a_very_long_file_name_that_takeout_cut_short.jpg",
            "A/renamed.jpg",
            "B/IMG_1.jpg",
        ]
        .into_iter()
        .collect();
        let t = |sidecar, title| sidecar_targets(sidecar, title, &media);
        assert_eq!(
            t("A/IMG_1.jpg.json", None),
            vec!["A/IMG_1.jpg", "A/IMG_1-edited.jpg"]
        );
        assert_eq!(
            t("A/IMG_1.jpg.supplemental-metadata.json", None),
            vec!["A/IMG_1.jpg", "A/IMG_1-edited.jpg"]
        );
        assert_eq!(t("A/IMG_1.jpg(1).json", None), vec!["A/IMG_1(1).jpg"]);
        assert_eq!(
            t("A/IMG_1.jpg.supplemental-metadata(1).json", None),
            vec!["A/IMG_1(1).jpg"]
        );
        assert_eq!(
            t("B/IMG_1.jpg.supplemental-me.json", None),
            vec!["B/IMG_1.jpg"]
        );
        // The media name was cut short in the sidecar's name.
        assert_eq!(
            t("A/a_very_long_file_name_that_takeout_cut_sh.json", None),
            vec!["A/a_very_long_file_name_that_takeout_cut_short.jpg"]
        );
        // Found by the sidecar's title.
        assert_eq!(
            t("A/other.jpg.json", Some("renamed.jpg")),
            vec!["A/renamed.jpg"]
        );
        // Ambiguous prefix or nothing: no match.
        assert!(t("A/IMG.json", None).is_empty());
        assert!(t("C/IMG_1.jpg.json", None).is_empty());
    }

    #[test]
    fn test_taken_time_from_meta() {
        let meta = r#"{"sidecar":"a.jpg.json","takeout":{"photoTakenTime":{"timestamp":"1700000000","formatted":"x"}}}"#;
        assert_eq!(
            takeout_taken_time(meta),
            Some(jiff::Timestamp::from_second(1_700_000_000).unwrap())
        );
        assert_eq!(takeout_taken_time("{}"), None);
    }
}
