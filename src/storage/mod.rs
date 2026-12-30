//! Sources of files: the [`Source`] trait, the [`Entry`] records sources
//! list, and the optional [`Mutator`] capability.
//!
//! A source only lists and reads. It never writes to the index: the scan
//! loop ([`scan::scan_source`]) consumes the listing and writes it through
//! the index's batch writer. Design: `docs/cloud-access-options-2026.md` §6.

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures_util::stream::BoxStream;
use std::fmt;
use std::path::Path;
use std::pin::Pin;
use tokio::io::AsyncRead;
use tracing::{debug, info};

use crate::config::{ArchiveConfig, Config};
use crate::db::FileRow;
use crate::media::Capture;

pub mod archive;
pub mod hash;
pub mod local;
pub mod rclone;
pub mod scan;
pub mod smugmug;
pub mod smugmug_mock;

pub use hash::{HashKind, Hashes};
pub use scan::{ScanReport, scan_source};

/// Where a copy of a file came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Provenance {
    /// The live library of the source.
    #[default]
    Live,
    /// A Google Takeout (or similar) export, with its date when known.
    Takeout(Option<String>),
    /// A folder written by an export tool (icloudpd, osxphotos, ...).
    Exporter(String),
}

impl Provenance {
    /// Parse the text form written by `Display`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.split_once(':') {
            None if text == "live" => Some(Provenance::Live),
            None if text == "takeout" => Some(Provenance::Takeout(None)),
            Some(("takeout", date)) => Some(Provenance::Takeout(Some(date.to_string()))),
            Some(("exporter", tool)) => Some(Provenance::Exporter(tool.to_string())),
            _ => None,
        }
    }
}

impl fmt::Display for Provenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Provenance::Live => f.write_str("live"),
            Provenance::Takeout(None) => f.write_str("takeout"),
            Provenance::Takeout(Some(date)) => write!(f, "takeout:{date}"),
            Provenance::Exporter(tool) => write!(f, "exporter:{tool}"),
        }
    }
}

/// One file (or remote object) as a source lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Name of the source (bucket) that listed it.
    pub source: String,
    /// The key of the file within its source, as stored in the index: raw
    /// path bytes for local files (canonical, absolute), the remote path
    /// for remote objects.
    pub path: Vec<u8>,
    /// Provider object id, when the source has stable ids.
    pub id: Option<String>,
    pub size: u64,
    pub mtime: Option<jiff::Timestamp>,
    /// Every digest the source knows for the file, by algorithm.
    pub hashes: Hashes,
    pub mime: Option<String>,
    pub provenance: Provenance,
    /// `(device, inode)` of a local file; None for remote objects.
    pub dev_inode: Option<(u64, u64)>,
    /// Extra metadata as a JSON object (an archive member's Takeout
    /// sidecar, see [`archive`]).
    pub meta: Option<String>,
    /// Capture time and camera of a photo or video (EXIF, QuickTime), when
    /// the source read the file's bytes during the scan ([`crate::media`]).
    pub capture: Option<Capture>,
}

impl Entry {
    pub fn new(source: impl Into<String>, path: impl Into<Vec<u8>>, size: u64) -> Self {
        Self {
            source: source.into(),
            path: path.into(),
            id: None,
            size,
            mtime: None,
            hashes: Hashes::new(),
            mime: None,
            provenance: Provenance::Live,
            dev_inode: None,
            meta: None,
            capture: None,
        }
    }

    /// Builder: add a digest.
    pub fn with_hash(mut self, kind: HashKind, hex: impl Into<String>) -> Self {
        self.hashes.insert(kind, hex.into());
        self
    }

    /// The path as text (lossy for non-UTF-8 paths).
    pub fn key(&self) -> String {
        String::from_utf8_lossy(&self.path).into_owned()
    }

    /// The index row for this entry.
    pub fn to_row(&self) -> FileRow {
        FileRow {
            path: self.path.clone(),
            size: self.size,
            mtime_ns: self
                .mtime
                .and_then(|t| i64::try_from(t.as_nanosecond()).ok()),
            dev: self.dev_inode.map(|(d, _)| d),
            inode: self.dev_inode.map(|(_, i)| i),
            mime: self.mime.clone(),
            object_id: self.id.clone(),
            provenance: Some(self.provenance.to_string()),
            meta: self.meta.clone(),
            capture: self.capture.clone(),
            hashes: self
                .hashes
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.clone()))
                .collect(),
        }
    }
}

/// What a source can do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caps {
    /// Digests `list` fills in (for entries where the provider has them).
    pub hashes: Vec<HashKind>,
    /// `open` can read file content.
    pub can_open: bool,
    /// `mutator()` returns a [`Mutator`].
    pub can_mutate: bool,
    /// Entry paths are local filesystem paths: the local safety gate
    /// (lstat, `(dev, inode)`, size, mtime, re-hash) applies to them.
    pub local_paths: bool,
}

/// A fallible stream of entries. An `Err` item means the listing failed
/// and is incomplete: the scan loop stops, keeps what it saw and prunes
/// nothing. Problems with single files that a source can skip (an
/// unreadable local file) are logged by the source, not sent as errors.
pub type EntryStream<'a> = BoxStream<'a, Result<Entry>>;

/// File content opened by [`Source::open`].
pub type Reader = Pin<Box<dyn AsyncRead + Send>>;

/// A place files live: a local tree, a cloud account, an archive.
#[async_trait]
pub trait Source: Send + Sync {
    /// Bucket name in the index ("local", "smugmug", a remote name).
    fn name(&self) -> &str;

    /// Implementation name recorded in `sources.kind` ("local", ...).
    fn kind(&self) -> &'static str;

    fn caps(&self) -> Caps;

    /// The part of the source this instance lists, as a path prefix of
    /// entry paths (None: the whole source). A complete scan prunes index
    /// rows under it that the listing did not contain.
    fn scan_root(&self) -> Option<&Path> {
        None
    }

    /// Every file under `scan_root`. Never writes to the index.
    fn list(&self) -> EntryStream<'_>;

    /// Read the content of the file at `path` (an `Entry::path`).
    async fn open(&self, path: &[u8]) -> Result<Reader>;

    /// Whether a complete scan reads this source's images (through
    /// [`Source::open`]) to compute their perceptual hashes
    /// ([`crate::similarity::hash_source_images`]). True where reading is
    /// cheap (local trees, local zips); remotes opt in per config, since
    /// every new image is downloaded once.
    fn phash_images(&self) -> bool {
        false
    }

    /// The mutation capability, when this source may be changed (local
    /// trees; remotes the user marked read-write). `caps().can_mutate` is
    /// true exactly when this is Some.
    fn mutator(&self) -> Option<&dyn Mutator> {
        None
    }
}

/// Changes to a source. Implementations do only the change: callers run
/// the safety gate (for local paths, `dedupe`'s pre-action check) before
/// every call.
pub trait Mutator: Send + Sync {
    /// Remove the file at `path`.
    fn delete(&self, path: &[u8]) -> Result<()>;

    /// Move the file at `from` to `to`, creating `to`'s parent directories.
    /// Fails if `to` exists.
    fn move_to(&self, from: &[u8], to: &[u8]) -> Result<()>;

    /// Remove every file in `paths`; one result per path, in order. The
    /// default calls [`Mutator::delete`] per path; remote mutators override
    /// it to do the whole batch in one process.
    fn delete_batch(&self, paths: &[&[u8]]) -> Vec<Result<()>> {
        paths.iter().map(|p| self.delete(p)).collect()
    }
}

/// The sources named in `config`, one per bucket.
pub fn load_sources(config: &Config) -> Result<Vec<Box<dyn Source>>> {
    let mut sources: Vec<Box<dyn Source>> = Vec::new();

    if let Some(local_config) = &config.local
        && local_config.specified()
        && local_config.valid()?
    {
        sources.push(Box::new(local::LocalSource::new(
            "local",
            &local_config.root_path,
        )?));
        debug!("Loaded LocalSource");
    }

    if let Some(smugmug_config) = &config.smugmug
        && smugmug_config.specified()
        && smugmug_config.valid()?
    {
        if smugmug_config.mock_mode {
            info!("Using MOCK SmugMug source (no real API calls)");
            sources.push(Box::new(smugmug_mock::MockSmugMugSource::new(
                smugmug_config.clone(),
            )?));
        } else {
            sources.push(Box::new(smugmug::SmugMugSource::new(
                smugmug_config.clone(),
            )?));
        }
        debug!("Loaded SmugMugSource (mock: {})", smugmug_config.mock_mode);
    }

    for rclone_config in &config.rclone {
        let source = rclone::RcloneSource::from_config(rclone_config).with_context(|| {
            format!(
                "Cannot use rclone remote '{}' ({})",
                rclone_config.name, rclone_config.remote
            )
        })?;
        debug!(
            "Loaded RcloneSource '{}' at {} (hashes: {:?})",
            rclone_config.name,
            source.root(),
            source.hashes()
        );
        sources.push(Box::new(source));
    }

    for archive_config in &config.archive {
        sources.push(
            load_archive(archive_config)
                .with_context(|| format!("Cannot use archive '{}'", archive_config.name))?,
        );
    }

    if sources.is_empty() {
        anyhow::bail!("No sources specified in config");
    }

    info!("Loaded {} sources", sources.len());
    for source in &sources {
        info!("  - {} ({})", source.name(), source.kind());
    }

    Ok(sources)
}

/// The source of one `[[archive]]` entry: a local zip ([`archive::ArchiveSource`])
/// or a zip in a cloud (an [`rclone::RcloneSource`] on `:archive:`).
fn load_archive(config: &ArchiveConfig) -> Result<Box<dyn Source>> {
    match (&config.path, &config.remote) {
        (Some(path), None) => {
            let source = archive::ArchiveSource::new(config.name.clone(), path)?
                .with_label(config.provenance.as_deref())?;
            debug!(
                "Loaded ArchiveSource '{}' at {} ({})",
                config.name,
                source.zip().display(),
                source.provenance()
            );
            Ok(Box::new(source))
        }
        (None, Some(_)) => {
            let source = rclone::RcloneSource::from_archive_config(config)?;
            debug!(
                "Loaded archive '{}' at {} through rclone",
                config.name,
                source.root()
            );
            Ok(Box::new(source))
        }
        _ => anyhow::bail!("set exactly one of `path` (a local zip) and `remote` (an rclone path)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LocalConfig, SmugMugConfig};
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn config(local: Option<PathBuf>, smugmug: bool) -> Config {
        Config {
            log_level: "info".to_string(),
            db_file: "test.db".to_string(),
            journal_file: None,
            profile: Default::default(),
            local: local.map(|root_path| LocalConfig { root_path }),
            smugmug: smugmug.then(|| SmugMugConfig {
                api_key: "test_key".to_string(),
                api_secret: "test_secret".to_string(),
                access_token: "test_token".to_string(),
                access_token_secret: "test_token_secret".to_string(),
                user_nickname: Some("test_user".to_string()),
                mock_mode: false,
            }),
            rclone: Vec::new(),
            archive: Vec::new(),
            similarity: Default::default(),
        }
    }

    fn names(sources: &[Box<dyn Source>]) -> Vec<&str> {
        sources.iter().map(|s| s.name()).collect()
    }

    #[test]
    fn test_load_sources_with_local() {
        let temp_dir = TempDir::new().unwrap();
        let sources = load_sources(&config(Some(temp_dir.path().into()), false)).unwrap();
        assert_eq!(names(&sources), vec!["local"]);
        assert_eq!(sources[0].kind(), "local");
        assert!(sources[0].caps().local_paths);
    }

    #[test]
    fn test_load_sources_with_smugmug() {
        let sources = load_sources(&config(None, true)).unwrap();
        assert_eq!(names(&sources), vec!["smugmug"]);
        assert!(!sources[0].caps().local_paths);
        assert!(sources[0].mutator().is_none());
    }

    #[test]
    fn test_load_sources_with_both() {
        let temp_dir = TempDir::new().unwrap();
        let sources = load_sources(&config(Some(temp_dir.path().into()), true)).unwrap();
        assert_eq!(names(&sources), vec!["local", "smugmug"]);
    }

    #[test]
    fn test_load_sources_with_none_fails() {
        let err = load_sources(&config(None, false)).err().unwrap();
        assert!(err.to_string().contains("No sources"), "{err}");
    }

    #[test]
    fn test_load_sources_with_invalid_local() {
        assert!(load_sources(&config(Some("/nonexistent/path".into()), false)).is_err());
    }

    #[test]
    fn test_provenance_text_round_trip() {
        for p in [
            Provenance::Live,
            Provenance::Takeout(None),
            Provenance::Takeout(Some("2024-05-01".into())),
            Provenance::Exporter("icloudpd".into()),
        ] {
            assert_eq!(Provenance::parse(&p.to_string()), Some(p));
        }
        assert_eq!(Provenance::parse("bogus"), None);
    }

    #[test]
    fn test_entry_to_row_carries_every_field() {
        let mut e = Entry::new("cloud", "a/b.jpg", 7)
            .with_hash(HashKind::Md5, "m")
            .with_hash(HashKind::Other("quickxor".into()), "q");
        e.id = Some("obj".into());
        e.mtime = Some(jiff::Timestamp::from_second(10).unwrap());
        e.mime = Some("image/jpeg".into());
        e.provenance = Provenance::Takeout(Some("2024".into()));
        e.dev_inode = Some((1, 2));
        let row = e.to_row();
        assert_eq!(row.key(), "a/b.jpg");
        assert_eq!(row.size, 7);
        assert_eq!(row.mtime_ns, Some(10_000_000_000));
        assert_eq!((row.dev, row.inode), (Some(1), Some(2)));
        assert_eq!(row.object_id.as_deref(), Some("obj"));
        assert_eq!(row.provenance.as_deref(), Some("takeout:2024"));
        assert_eq!(row.hash("md5"), Some("m"));
        assert_eq!(row.hash("quickxor"), Some("q"));
    }
}
