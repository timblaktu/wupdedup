//! Remotes reached through the `rclone` binary: [`RcloneSource`].
//!
//! rclone owns all cloud authentication and access (plan 002 D4); this
//! module only runs it. Listing is `rclone lsjson -R --files-only` with the
//! provider's own hashes (`--hash` with explicit `--hash-type`s: plain
//! `--hash` makes the local backend compute every algorithm it knows, about
//! 15x slower, see `docs/rclone-analysis-2026.md`). `lsjson --hash` never
//! downloads, so on backends without hashes entries arrive with none: those
//! files "need download" and are counted, not fetched. For the same reason
//! rclone entries carry no capture metadata ([`crate::media`]): reading
//! EXIF would mean a download per photo, so remote files take no part in
//! same-moment review groups until a later task streams them through
//! `open` (P13 hashes pixels that way).
//!
//! Index key scheme: an entry's path is the full rclone path of the object,
//! `<root>/<Path>` (`photos:2024/a.jpg`, `:local:/data/a.jpg`), so `open`
//! and the mutations pass the key to rclone unchanged, and the root is the
//! pruning prefix of a scan.
//!
//! Mutations (only through [`Source::mutator`] when the remote is marked
//! `read_write`): `rclone deletefile`, `rclone moveto` (never over an
//! existing target), and a batch delete that removes many files in one
//! rclone process (`rclone delete --no-traverse --files-from-raw -`, which
//! looks up exactly the listed paths and deletes nothing else), then checks
//! which ones are gone. One rclone process costs about 0.27 s
//! (`docs/rclone-analysis-2026.md`), so per-file processes do not scale.

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::task::{Context as TaskContext, Poll};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, ReadBuf};
use tokio::process::{ChildStdout, Command};
use tracing::{debug, info, warn};

use crate::config::{ArchiveConfig, RcloneConfig};
use crate::storage::archive;
use crate::storage::{Caps, Entry, EntryStream, HashKind, Mutator, Provenance, Reader, Source};

/// Oldest rclone release this module is tested against.
pub const MIN_VERSION: (u32, u32) = (1, 72);

/// Environment variable naming the rclone binary (default: `rclone` on
/// PATH; the Nix wrapper puts a pinned one there).
pub const RCLONE_BIN_ENV: &str = "WUPDEDUP_RCLONE";

/// Entries buffered between the lsjson reader task and the scan loop.
const CHANNEL_DEPTH: usize = 1024;

/// Lines of rclone's stderr kept for error messages.
const STDERR_TAIL: usize = 20;

/// Digests picked when the configuration names none, best first: the first
/// one the backend supports is listed. MD5 first because cross-source
/// grouping matches on `(size, md5)`.
const PREFERRED_HASHES: [&str; 3] = ["md5", "sha1", "sha256"];

/// rclone flags refused in `extra_args`: filters change what a listing
/// returns, so a scan would prune files that still exist (`--max-age`) and
/// `rclone delete --files-from-raw` would mix rules; excludes go in
/// `exclude`, which only the listing gets. Log flags would hide the ERROR
/// lines the completeness guard reads. `--config` has its own key.
const REFUSED_FLAGS: [&str; 26] = [
    "--include",
    "--include-from",
    "--exclude",
    "--exclude-from",
    "--exclude-if-present",
    "--filter",
    "--filter-from",
    "--files-from",
    "--files-from-raw",
    "--min-size",
    "--max-size",
    "--min-age",
    "--max-age",
    "--max-depth",
    "--hash-filter",
    "--metadata-include",
    "--metadata-include-from",
    "--metadata-exclude",
    "--metadata-exclude-from",
    "--metadata-filter",
    "--metadata-filter-from",
    "--quiet",
    "--log-level",
    "--log-file",
    "--syslog",
    "--config",
];

/// rclone environment variables refused for the same reasons: an
/// `RCLONE_<FLAG>` variable applies to every rclone process, of every
/// source. A directory exclude there also turns off Drive's fast ListR
/// listing (about 7x slower, docs/rclone-listing-research-2026.md).
const REFUSED_ENV: [&str; 19] = [
    "RCLONE_INCLUDE",
    "RCLONE_INCLUDE_FROM",
    "RCLONE_EXCLUDE",
    "RCLONE_EXCLUDE_FROM",
    "RCLONE_EXCLUDE_IF_PRESENT",
    "RCLONE_FILTER",
    "RCLONE_FILTER_FROM",
    "RCLONE_FILES_FROM",
    "RCLONE_FILES_FROM_RAW",
    "RCLONE_MIN_SIZE",
    "RCLONE_MAX_SIZE",
    "RCLONE_MIN_AGE",
    "RCLONE_MAX_AGE",
    "RCLONE_MAX_DEPTH",
    "RCLONE_HASH_FILTER",
    "RCLONE_QUIET",
    "RCLONE_LOG_FILE",
    "RCLONE_SYSLOG",
    "RCLONE_LOG_LEVEL",
];

/// Refuse `extra_args` that [`REFUSED_FLAGS`] names (as `--flag`,
/// `--flag=value`, or a short `-q` cluster).
fn check_extra_args(args: &[String]) -> Result<()> {
    for arg in args {
        let name = arg.split('=').next().unwrap_or(arg);
        let short_quiet = arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('q');
        if REFUSED_FLAGS.contains(&name) || short_quiet {
            bail!(
                "extra_args may not contain {arg}: filters belong in `exclude` (listing \
                 only), and log flags would hide the errors that mark a listing incomplete"
            );
        }
    }
    Ok(())
}

/// Refuse a set [`REFUSED_ENV`] variable (`get` reads the environment).
/// `RCLONE_LOG_LEVEL` is allowed at levels that still print ERROR lines.
fn check_env(get: impl Fn(&str) -> Option<String>) -> Result<()> {
    for var in REFUSED_ENV {
        let Some(value) = get(var).filter(|v| !v.is_empty()) else {
            continue;
        };
        if var == "RCLONE_LOG_LEVEL"
            && ["DEBUG", "INFO", "NOTICE", "ERROR"].contains(&value.to_ascii_uppercase().as_str())
        {
            continue;
        }
        bail!(
            "{var}={value} is set: it applies to every rclone process of every source. Unset \
             it and put excludes in the source's `exclude = [...]` ([[rclone]] in the config, \
             see docs/DRY-RUN.md)"
        );
    }
    Ok(())
}

/// Whether one rclone stderr line is an error: the text log (`... ERROR :
/// path: msg`) or the JSON log (`"level":"error"`). rclone can log listing
/// errors and still exit 0 (rclone issue #10791), so these mark a listing
/// incomplete.
fn is_error_line(line: &str) -> bool {
    line.contains("ERROR : ")
        || line.contains("CRITICAL: ")
        || line.contains(r#""level":"error""#)
        || line.contains(r#""level":"critical""#)
}

/// How to run rclone: the binary, the config file, and extra flags for
/// every call (a source's `extra_args`).
#[derive(Debug, Clone)]
pub struct Rclone {
    bin: PathBuf,
    config_file: Option<PathBuf>,
    extra_args: Vec<String>,
}

impl Rclone {
    /// rclone from [`RCLONE_BIN_ENV`] or PATH, using `config_file` (None:
    /// rclone's own default config). Fails when rclone cannot be run or is
    /// older than [`MIN_VERSION`].
    pub fn new(config_file: Option<PathBuf>) -> Result<Self> {
        let bin = std::env::var_os(RCLONE_BIN_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("rclone"));
        Self::with_bin(bin, config_file)
    }

    /// [`Rclone::new`] with an explicit binary.
    pub fn with_bin(bin: impl Into<PathBuf>, config_file: Option<PathBuf>) -> Result<Self> {
        check_env(|v| std::env::var(v).ok())?;
        let rclone = Self {
            bin: bin.into(),
            config_file,
            extra_args: Vec::new(),
        };
        let version = rclone.version()?;
        if version < MIN_VERSION {
            bail!(
                "{} is version {}.{}, wupdedup needs rclone >= {}.{}",
                rclone.bin.display(),
                version.0,
                version.1,
                MIN_VERSION.0,
                MIN_VERSION.1
            );
        }
        debug!(
            "Using {} v{}.{}",
            rclone.bin.display(),
            version.0,
            version.1
        );
        Ok(rclone)
    }

    /// Builder: flags added to every rclone call (`--drive-skip-shortcuts`,
    /// `--checkers 16`, ...). Filter and log flags are refused
    /// (see `REFUSED_FLAGS`).
    pub fn with_extra_args(mut self, extra_args: Vec<String>) -> Result<Self> {
        check_extra_args(&extra_args)?;
        self.extra_args = extra_args;
        Ok(self)
    }

    /// Arguments every invocation gets: never prompt, the config file, and
    /// the extra flags.
    fn base_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--ask-password=false".into()];
        if let Some(config) = &self.config_file {
            args.push("--config".into());
            args.push(config.into());
        }
        args.extend(self.extra_args.iter().map(OsString::from));
        args
    }

    fn std_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.bin);
        cmd.args(self.base_args()).stdin(Stdio::null());
        cmd
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(self.base_args()).stdin(Stdio::null());
        cmd
    }

    /// The error for a failed spawn: a clear message when rclone is missing.
    fn spawn_error(&self, e: io::Error) -> anyhow::Error {
        if e.kind() == io::ErrorKind::NotFound {
            anyhow!(
                "rclone not found ({}): install rclone >= {}.{}, use the Nix package \
                 (it puts rclone on PATH), or set {RCLONE_BIN_ENV}",
                self.bin.display(),
                MIN_VERSION.0,
                MIN_VERSION.1
            )
        } else {
            anyhow::Error::new(e).context(format!("Failed to run {}", self.bin.display()))
        }
    }

    /// Run a short command to completion; any exit status is returned.
    fn output(&self, args: &[&str]) -> Result<std::process::Output> {
        self.std_command()
            .args(args)
            .output()
            .map_err(|e| self.spawn_error(e))
    }

    /// Run a command with `input` on its stdin (written from a thread, so a
    /// large input cannot deadlock against a full stdout pipe).
    fn output_with_stdin(&self, args: &[&str], input: Vec<u8>) -> Result<std::process::Output> {
        let mut child = self
            .std_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| self.spawn_error(e))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let output = child
            .wait_with_output()
            .with_context(|| format!("Failed to wait for rclone {}", args.join(" ")))?;
        match writer.join() {
            Ok(Ok(())) => {}
            // rclone exited without reading everything; its status says why.
            Ok(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe => {}
            Ok(Err(e)) => return Err(e).context("Failed to write rclone's stdin"),
            Err(_) => bail!("rclone stdin writer panicked"),
        }
        Ok(output)
    }

    /// Run a short command to completion and return its stdout.
    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.output(args)?;
        if !output.status.success() {
            bail!(
                "rclone {} failed ({}): {}",
                args.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// `(major, minor)` from `rclone version`.
    pub fn version(&self) -> Result<(u32, u32)> {
        let out = self.run(&["version"])?;
        parse_version(&out).with_context(|| format!("Unexpected `rclone version` output: {out}"))
    }

    /// Modification time of the object at `path` (`rclone lsjson --stat`),
    /// None when it cannot be read.
    pub fn mod_time(&self, path: &str) -> Option<jiff::Timestamp> {
        let out = self.run(&["lsjson", "--stat", path]).ok()?;
        let item: LsjsonItem = serde_json::from_str(&out).ok()?;
        item.mod_time?.parse().ok()
    }

    /// Hash algorithms the backend at `root` supports
    /// (`rclone backend features`).
    pub fn supported_hashes(&self, root: &str) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Features {
            #[serde(rename = "Hashes", default)]
            hashes: Vec<String>,
        }
        let out = self.run(&["backend", "features", root])?;
        let features: Features = serde_json::from_str(&out)
            .with_context(|| format!("Unexpected `rclone backend features {root}` output"))?;
        Ok(features.hashes)
    }
}

/// `(major, minor)` from the first line of `rclone version`
/// (`rclone v1.75.0`, `rclone v1.76.0-beta.1234...`).
fn parse_version(out: &str) -> Option<(u32, u32)> {
    let word = out.lines().next()?.split_whitespace().nth(1)?;
    let mut parts = word.strip_prefix('v')?.split(['.', '-']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The hashes to list when the configuration names none: the first of
/// [`PREFERRED_HASHES`] the backend supports, else the first it supports,
/// else none (a hashless backend).
fn default_hashes(supported: &[String]) -> Vec<HashKind> {
    let supported: Vec<String> = supported.iter().map(|h| h.to_ascii_lowercase()).collect();
    PREFERRED_HASHES
        .iter()
        .find(|p| supported.iter().any(|s| s == *p))
        .map(|p| p.to_string())
        .or_else(|| supported.first().cloned())
        .map(|h| vec![HashKind::parse(&h)])
        .unwrap_or_default()
}

/// Normalize a remote root: trailing slashes go, except the one of an
/// absolute local root `/`.
fn normalize_root(root: &str) -> Result<String> {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        bail!("rclone remote root is empty");
    }
    let without = trimmed.trim_end_matches('/');
    Ok(if without.is_empty() || without.ends_with(':') {
        // "/" or "remote:/" keep their slash: "remote:/" is the absolute
        // root on some backends and differs from "remote:".
        if trimmed.ends_with('/') {
            format!("{without}/")
        } else {
            without.to_string()
        }
    } else {
        without.to_string()
    })
}

/// The index key of the object at `rel` (lsjson `Path`) under `root`.
fn join_key(root: &str, rel: &str) -> String {
    if root.ends_with(':') || root.ends_with('/') {
        format!("{root}{rel}")
    } else {
        format!("{root}/{rel}")
    }
}

/// One `lsjson` item (fields wupdedup uses).
#[derive(Debug, Deserialize)]
struct LsjsonItem {
    #[serde(rename = "Path")]
    path: String,
    #[serde(rename = "Size")]
    size: i64,
    #[serde(rename = "MimeType", default)]
    mime_type: Option<String>,
    #[serde(rename = "ModTime", default)]
    mod_time: Option<String>,
    #[serde(rename = "IsDir", default)]
    is_dir: bool,
    #[serde(rename = "ID", default)]
    id: Option<String>,
    #[serde(rename = "Hashes", default)]
    hashes: BTreeMap<String, String>,
}

/// What one `lsjson` output line holds.
#[derive(Debug)]
enum Line {
    /// `[`, `]` or blank.
    Frame,
    Item(LsjsonItem),
}

/// Parse one line of `lsjson` output: rclone streams `[`, then one object
/// per line followed by `,` (except the last), then `]`.
fn parse_line(line: &str) -> Result<Line> {
    let line = line.trim();
    if line.is_empty() || line == "[" || line == "]" {
        return Ok(Line::Frame);
    }
    let object = line.strip_suffix(',').unwrap_or(line);
    let item = serde_json::from_str(object)
        .with_context(|| format!("Unexpected rclone lsjson line: {line}"))?;
    Ok(Line::Item(item))
}

/// Why an lsjson item did not become an entry.
#[derive(Debug, PartialEq, Eq)]
enum Skip {
    Dir,
    /// Size -1: the backend does not know it (Google Docs and the like).
    UnknownSize,
    /// A Google Takeout sidecar inside an archive (metadata, not media).
    Sidecar,
}

/// The entry for one lsjson item. Empty hash values (a hash the backend
/// could not read for this object) are dropped.
fn to_entry(
    source: &str,
    root: &str,
    provenance: &Provenance,
    item: LsjsonItem,
) -> Result<Entry, Skip> {
    if item.is_dir {
        return Err(Skip::Dir);
    }
    let size = u64::try_from(item.size).map_err(|_| Skip::UnknownSize)?;
    let mut entry = Entry::new(source, join_key(root, &item.path).into_bytes(), size);
    entry.provenance = provenance.clone();
    entry.id = item.id.filter(|id| !id.is_empty());
    entry.mime = item.mime_type.filter(|m| !m.is_empty());
    entry.mtime = item.mod_time.as_deref().and_then(|t| {
        t.parse::<jiff::Timestamp>()
            .inspect_err(|e| debug!("Unparsable ModTime {t:?} of {}: {e}", item.path))
            .ok()
    });
    for (algo, digest) in item.hashes {
        if !digest.is_empty() {
            entry
                .hashes
                .insert(HashKind::parse(&algo), digest.to_ascii_lowercase());
        }
    }
    Ok(entry)
}

/// A remote (or a path inside one) listed through rclone. Its
/// [`Mutator`] is offered only when the remote is marked read-write.
///
/// A root on rclone's archive backend (`:archive:remote:path.zip`) makes an
/// archive source: kind `archive`, never read-write, Takeout sidecars
/// (recognized by name) skipped, provenance `takeout` by default (see
/// [`archive`]).
pub struct RcloneSource {
    name: String,
    root: String,
    hashes: Vec<HashKind>,
    rclone: Rclone,
    read_write: bool,
    provenance: Provenance,
    /// Download new images during scans for their perceptual hash.
    phash: bool,
    /// rclone `--exclude` patterns for the listing only.
    exclude: Vec<String>,
}

/// What [`RcloneSource::stat_many`] found.
#[derive(Debug, Default)]
pub struct Stat {
    /// Entries found, by key.
    pub found: HashMap<Vec<u8>, Entry>,
    /// rclone exited 0: every path not in `found` does not exist. When
    /// false, some paths could not be read and their absence proves nothing.
    pub complete: bool,
    /// The tail of rclone's stderr, for messages.
    pub stderr: String,
}

/// Keys rclone cannot take in a `--files-from-raw` list (one path per line).
fn fits_in_list(rel: &str) -> bool {
    !rel.contains(['\n', '\r'])
}

/// The remote part of an rclone path, up to and including its colon
/// (`photos:` of `photos:2024/a.jpg`, `:local:` of `:local:/data`); empty
/// for a plain local path.
fn remote_prefix(key: &str) -> &str {
    let start = usize::from(key.starts_with(':'));
    match key[start..].find(':') {
        Some(i) => &key[..start + i + 1],
        None => "",
    }
}

/// The last lines of an rclone stderr, trimmed.
fn stderr_tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(STDERR_TAIL)..]
        .join("\n")
        .trim()
        .to_string()
}

impl RcloneSource {
    /// Source `name` over the rclone path `root` (`remote:`, `remote:dir`,
    /// `:local:/dir`). `hashes` are the digests to list; empty means pick
    /// one the backend supports (asks `rclone backend features`).
    pub fn new(
        name: impl Into<String>,
        root: &str,
        hashes: Vec<HashKind>,
        rclone: Rclone,
    ) -> Result<Self> {
        let root = normalize_root(root)?;
        let hashes = if hashes.is_empty() {
            let picked = default_hashes(&rclone.supported_hashes(&root)?);
            if picked.is_empty() {
                warn!(
                    "{root} lists no hashes: its files will need a download to be compared \
                     (not done yet)"
                );
            }
            picked
        } else {
            hashes
        };
        let provenance = if archive::is_rclone_archive(&root) {
            Provenance::Takeout(archive::takeout_date_from_name(&root))
        } else {
            Provenance::Live
        };
        Ok(Self {
            name: name.into(),
            root,
            hashes,
            rclone,
            read_write: false,
            provenance,
            phash: false,
            exclude: Vec::new(),
        })
    }

    /// The source described by one `[[rclone]]` config entry.
    pub fn from_config(config: &RcloneConfig) -> Result<Self> {
        if config.read_write && archive::is_rclone_archive(config.remote.trim()) {
            bail!(
                "{} is inside an archive: archives are read-only, remove read_write",
                config.remote
            );
        }
        let rclone =
            Rclone::new(config.config_file.clone())?.with_extra_args(config.extra_args.clone())?;
        let hashes = config
            .hash_types
            .iter()
            .map(|h| HashKind::parse(h))
            .collect();
        Ok(
            Self::new(config.name.clone(), &config.remote, hashes, rclone)?
                .with_read_write(config.read_write)
                .with_phash(config.phash)
                .with_exclude(config.exclude.clone()),
        )
    }

    /// The archive source described by one `[[archive]]` entry with a
    /// `remote` (the zip's rclone path; `:archive:` is added when missing).
    pub fn from_archive_config(config: &ArchiveConfig) -> Result<Self> {
        let remote = config
            .remote
            .as_deref()
            .context("[[archive]] entry has no remote")?
            .trim();
        let root = if archive::is_rclone_archive(remote) {
            remote.to_string()
        } else {
            format!("{}{remote}", archive::RCLONE_PREFIX)
        };
        let rclone = Rclone::new(config.config_file.clone())?;
        let hashes = config
            .hash_types
            .iter()
            .map(|h| HashKind::parse(h))
            .collect();
        let source = Self::new(config.name.clone(), &root, hashes, rclone)?;
        let zip = &root[archive::RCLONE_PREFIX.len()..];
        let provenance = archive::archive_provenance(config.provenance.as_deref(), zip, || {
            source.rclone.mod_time(zip)
        })?;
        Ok(source.with_provenance(provenance))
    }

    /// Builder: allow (or forbid) mutations through [`Source::mutator`].
    /// An archive root stays read-only whatever is asked.
    pub fn with_read_write(mut self, read_write: bool) -> Self {
        if read_write && self.is_archive() {
            warn!("{} is inside an archive: staying read-only", self.root);
        }
        self.read_write = read_write && !self.is_archive();
        self
    }

    /// Builder: download new images during complete scans to compute their
    /// perceptual hash ([`Source::phash_images`]). Each content is
    /// downloaded once: its BLAKE3 is remembered under the listed digest
    /// (`content_aliases`), so rescans reuse the hash. Files listed without
    /// any digest are never downloaded for it.
    pub fn with_phash(mut self, phash: bool) -> Self {
        self.phash = phash;
        self
    }

    /// Builder: rclone `--exclude` patterns (`/Personal Vault/**`) for this
    /// source's listing only. Files they match are not indexed, and rows of
    /// them from earlier scans are pruned like deleted files. A directory
    /// pattern (`**` or a trailing `/`) turns off rclone's ListR listing for
    /// this source, which is slow on Drive and costs nothing on OneDrive.
    pub fn with_exclude(mut self, exclude: Vec<String>) -> Self {
        self.exclude = exclude;
        self
    }

    /// Builder: tag every listed entry with `provenance`.
    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// Whether the root is on rclone's archive backend.
    pub fn is_archive(&self) -> bool {
        archive::is_rclone_archive(&self.root)
    }

    /// Whether the remote is marked read-write.
    pub fn read_write(&self) -> bool {
        self.read_write
    }

    /// The path of `key` relative to the root (the inverse of the key
    /// scheme); fails for keys outside the root.
    pub fn relative<'k>(&self, key: &'k [u8]) -> Result<&'k str> {
        let key = std::str::from_utf8(key).context("rclone keys are UTF-8")?;
        let rest = key
            .strip_prefix(self.root.as_str())
            .with_context(|| format!("{key} is not under this source's root {}", self.root))?;
        let rel = if self.root.ends_with(':') || self.root.ends_with('/') {
            rest
        } else {
            rest.strip_prefix('/')
                .with_context(|| format!("{key} is not under this source's root {}", self.root))?
        };
        if rel.is_empty() {
            bail!("{key} is the root of the source, not a file in it");
        }
        Ok(rel)
    }

    /// Look up exactly the files `keys` (no directory listing: rclone's
    /// `--no-traverse --files-from-raw` asks the backend for each path),
    /// with the provider's `hashes`. One rclone process for all of them.
    pub fn stat_many(&self, keys: &[&[u8]], hashes: &[HashKind]) -> Result<Stat> {
        let mut input = Vec::new();
        for key in keys {
            let rel = self.relative(key)?;
            if !fits_in_list(rel) {
                bail!("{rel:?} contains a line break; rclone cannot look it up in a list");
            }
            input.extend_from_slice(rel.as_bytes());
            input.push(b'\n');
        }
        if keys.is_empty() {
            return Ok(Stat {
                complete: true,
                ..Stat::default()
            });
        }
        let mut args = vec!["lsjson", "-R", "--files-only", "--no-traverse"];
        if !hashes.is_empty() {
            args.push("--hash");
            for h in hashes {
                args.push("--hash-type");
                args.push(h.as_str());
            }
        }
        args.extend(["--files-from-raw", "-", self.root.as_str()]);
        debug!("rclone {} ({} paths)", args.join(" "), keys.len());
        let output = self.rclone.output_with_stdin(&args, input)?;
        let mut found = HashMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Line::Item(item) = parse_line(line)?
                && let Ok(entry) = to_entry(&self.name, &self.root, &self.provenance, item)
            {
                found.insert(entry.path.clone(), entry);
            }
        }
        Ok(Stat {
            found,
            complete: output.status.success(),
            stderr: stderr_tail(&output.stderr),
        })
    }

    /// Whether anything (file or directory) exists at `key`
    /// (`rclone lsjson --stat`; exit 3 or 4 means not found).
    fn exists(&self, key: &str) -> Result<bool> {
        let output = self.rclone.output(&["lsjson", "--stat", key])?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(3) | Some(4) => Ok(false),
            _ => bail!(
                "rclone lsjson --stat {key} failed ({}): {}",
                output.status,
                stderr_tail(&output.stderr)
            ),
        }
    }

    /// The normalized rclone root.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Hashes `list` asks rclone for.
    pub fn hashes(&self) -> &[HashKind] {
        &self.hashes
    }

    fn lsjson_args(&self) -> Vec<String> {
        let mut args = vec!["lsjson".to_string(), "-R".into(), "--files-only".into()];
        if !self.hashes.is_empty() {
            args.push("--hash".into());
            for h in &self.hashes {
                args.push("--hash-type".into());
                args.push(h.as_str().to_string());
            }
        }
        for pattern in &self.exclude {
            args.push("--exclude".into());
            args.push(pattern.clone());
        }
        args.push(self.root.clone());
        args
    }

    /// Run lsjson and send its entries; a final `Err` when rclone fails.
    async fn produce(
        name: String,
        root: String,
        provenance: Provenance,
        mut cmd: Command,
        tx: tokio::sync::mpsc::Sender<Result<Entry>>,
    ) {
        let result = Self::produce_inner(&name, &root, &provenance, &mut cmd, &tx).await;
        if let Err(e) = result {
            let _ = tx.send(Err(e)).await;
        }
    }

    async fn produce_inner(
        name: &str,
        root: &str,
        provenance: &Provenance,
        cmd: &mut Command,
        tx: &tokio::sync::mpsc::Sender<Result<Entry>>,
    ) -> Result<()> {
        // kill_on_drop: when the scan loop stops early, rclone goes too.
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("Failed to start rclone lsjson")?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let stderr_task = tokio::spawn(read_tail(stderr));

        let mut lines = BufReader::new(stdout).lines();
        let (mut listed, mut hashless, mut unknown_size) = (0usize, 0usize, 0usize);
        let mut sidecars = 0usize;
        let in_archive = archive::is_rclone_archive(root);
        while let Some(line) = lines.next_line().await? {
            let Line::Item(item) = parse_line(&line)? else {
                continue;
            };
            let item = if in_archive && archive::is_sidecar_name(&item.path) {
                Err(Skip::Sidecar)
            } else {
                Ok(item)
            };
            match item.and_then(|item| to_entry(name, root, provenance, item)) {
                Ok(entry) => {
                    if entry.hashes.is_empty() {
                        hashless += 1;
                    }
                    listed += 1;
                    if tx.send(Ok(entry)).await.is_err() {
                        // The scan loop dropped the stream.
                        return Ok(());
                    }
                }
                Err(Skip::Dir) => {}
                Err(Skip::UnknownSize) => unknown_size += 1,
                Err(Skip::Sidecar) => sidecars += 1,
            }
        }
        let status = child.wait().await?;
        let stderr = stderr_task.await.unwrap_or_default();
        if !status.success() {
            // Non-zero means some directories were not listed: the listing
            // is incomplete, so the scan must not prune.
            bail!(
                "rclone lsjson {root} failed ({status}) after {listed} entries: {}",
                stderr.tail.join("\n")
            );
        }
        if stderr.errors > 0 {
            // rclone can drop a listing error and exit 0 (Drive ListR, rclone
            // issue #10791); an ERROR line means the same as a failure here.
            bail!(
                "rclone lsjson {root} exited 0 after {listed} entries but logged {} errors, so \
                 the listing may be incomplete (rclone issue #10791). First: {}",
                stderr.errors,
                stderr.first_errors.join(" | ")
            );
        }
        if unknown_size > 0 {
            warn!("{root}: skipped {unknown_size} objects of unknown size");
        }
        if sidecars > 0 {
            info!("{root}: skipped {sidecars} Takeout sidecars (metadata, not media)");
        }
        if hashless > 0 {
            warn!(
                "{root}: {hashless} of {listed} files have no provider hash and need a \
                 download to be compared (not done yet)"
            );
        }
        info!("rclone listed {listed} files under {root}");
        Ok(())
    }
}

/// Error lines quoted in a guard message.
const FIRST_ERRORS: usize = 3;

/// What a listing's stderr said.
#[derive(Debug, Default)]
struct StderrSummary {
    /// The last [`STDERR_TAIL`] lines.
    tail: Vec<String>,
    /// Lines that are errors ([`is_error_line`]).
    errors: usize,
    /// The first [`FIRST_ERRORS`] of them.
    first_errors: Vec<String>,
}

/// Read a child's stderr to its end: the tail and the error lines.
async fn read_tail(stderr: impl AsyncRead + Unpin) -> StderrSummary {
    let mut lines = BufReader::new(stderr).lines();
    let mut tail = std::collections::VecDeque::with_capacity(STDERR_TAIL);
    let mut summary = StderrSummary::default();
    while let Ok(Some(line)) = lines.next_line().await {
        if is_error_line(&line) {
            summary.errors += 1;
            if summary.first_errors.len() < FIRST_ERRORS {
                summary.first_errors.push(line.trim().to_string());
            }
        }
        if tail.len() == STDERR_TAIL {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    summary.tail = tail.into();
    summary
}

#[async_trait]
impl Source for RcloneSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> &'static str {
        if self.is_archive() {
            archive::KIND
        } else {
            "rclone"
        }
    }

    fn caps(&self) -> Caps {
        Caps {
            hashes: self.hashes.clone(),
            can_open: true,
            can_mutate: self.read_write,
            local_paths: false,
        }
    }

    /// Keys start with the root, so the root is the pruning prefix. A
    /// whole remote (`remote:`) has no `/` after it to anchor a prefix:
    /// it scans the whole bucket.
    fn scan_root(&self) -> Option<&Path> {
        (!self.root.ends_with(':')).then(|| Path::new(&self.root))
    }

    fn list(&self) -> EntryStream<'_> {
        let (tx, rx) = tokio::sync::mpsc::channel(CHANNEL_DEPTH);
        let mut cmd = self.rclone.command();
        cmd.args(self.lsjson_args());
        debug!("Running {:?}", cmd.as_std());
        tokio::spawn(Self::produce(
            self.name.clone(),
            self.root.clone(),
            self.provenance.clone(),
            cmd,
            tx,
        ));
        futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
        .boxed()
    }

    async fn open(&self, path: &[u8]) -> Result<Reader> {
        let key = std::str::from_utf8(path).context("rclone keys are UTF-8")?;
        if !key.starts_with(self.root.as_str()) {
            bail!("{key} is not under this source's root {}", self.root);
        }
        let mut child = self
            .rclone
            .command()
            .args(["cat", key])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("Failed to start rclone cat {key}"))?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");
        let key = key.to_string();
        // rclone prints little to stderr, so reading it only after stdout
        // ends cannot fill the pipe in practice.
        let done = Box::pin(async move {
            let mut err = String::new();
            let _ = stderr.read_to_string(&mut err).await;
            let status = child.wait().await;
            (status, err, key)
        });
        Ok(Box::pin(CatReader {
            stdout,
            done: Some(done),
        }))
    }

    fn mutator(&self) -> Option<&dyn Mutator> {
        self.read_write.then_some(self as &dyn Mutator)
    }

    fn phash_images(&self) -> bool {
        self.phash
    }

    /// Cloud listings can come back short without an error (rclone issue
    /// #10791), so a scan holds a large prune back.
    fn guard_prune(&self) -> bool {
        true
    }
}

/// Mutations of objects under the source's root. Reached through
/// [`Source::mutator`], which offers them only for read-write remotes;
/// callers verify each file first (`plan::apply`'s remote gate).
impl Mutator for RcloneSource {
    fn delete(&self, path: &[u8]) -> Result<()> {
        self.relative(path)?;
        let key = std::str::from_utf8(path)?;
        self.rclone.run(&["deletefile", key])?;
        info!("Deleted {key}");
        Ok(())
    }

    /// `rclone moveto`, never over an existing target: the target is
    /// checked first, the move runs with `--ignore-existing` (so a target
    /// that appears meanwhile is not replaced), and the source must be gone
    /// afterwards. The target must be on the same remote.
    fn move_to(&self, from: &[u8], to: &[u8]) -> Result<()> {
        self.relative(from)?;
        let from = std::str::from_utf8(from)?;
        let to = std::str::from_utf8(to).context("rclone keys are UTF-8")?;
        if remote_prefix(to) != remote_prefix(&self.root) {
            bail!(
                "Refusing to move {from} to {to}: the target is not on remote {}",
                remote_prefix(&self.root)
            );
        }
        if self.exists(to)? {
            bail!("Refusing to move {from} to {to}: the target exists");
        }
        self.rclone
            .run(&["moveto", "--ignore-existing", from, to])?;
        if self.exists(from)? {
            bail!("{from} was not moved to {to} (the target appeared meanwhile?)");
        }
        info!("Moved {from} -> {to}");
        Ok(())
    }

    /// One `rclone delete --no-traverse --files-from-raw -` for all paths,
    /// then one lookup of the same paths: a path still there failed (when
    /// that lookup is incomplete, the paths it did not return are checked
    /// one by one). With
    /// `--files-from-raw` rclone's filter matches the listed paths exactly
    /// (no globs; a listed directory is not a file and is left alone) and
    /// `--no-traverse` looks each one up instead of listing directories.
    /// Paths with line breaks go through `deletefile` one by one.
    fn delete_batch(&self, paths: &[&[u8]]) -> Vec<Result<()>> {
        let mut results: Vec<Option<Result<()>>> = paths.iter().map(|_| None).collect();
        let mut batch: Vec<usize> = Vec::new();
        let mut input = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            match self.relative(path) {
                Err(e) => results[i] = Some(Err(e)),
                Ok(rel) if !fits_in_list(rel) => results[i] = Some(self.delete(path)),
                Ok(rel) => {
                    batch.push(i);
                    input.extend_from_slice(rel.as_bytes());
                    input.push(b'\n');
                }
            }
        }
        // Never run `rclone delete` without a list: with no filter it would
        // delete everything under the root.
        if !batch.is_empty() {
            let outcome = self.rclone.output_with_stdin(
                &[
                    "delete",
                    "--no-traverse",
                    "--files-from-raw",
                    "-",
                    self.root.as_str(),
                ],
                input,
            );
            let keys: Vec<&[u8]> = batch.iter().map(|&i| paths[i]).collect();
            match outcome {
                Err(e) => {
                    let msg = format!("{e:#}");
                    for &i in &batch {
                        results[i] = Some(Err(anyhow!("rclone delete failed: {msg}")));
                    }
                }
                Ok(output) => {
                    info!(
                        "rclone delete: {} files under {} in one process ({})",
                        batch.len(),
                        self.root,
                        output.status
                    );
                    let detail = format!("{}: {}", output.status, stderr_tail(&output.stderr));
                    match self.stat_many(&keys, &[]) {
                        Err(e) => {
                            let msg = format!("{e:#}");
                            for &i in &batch {
                                results[i] =
                                    Some(Err(anyhow!("could not check the delete: {msg}")));
                            }
                        }
                        Ok(stat) => {
                            for &i in &batch {
                                let key = String::from_utf8_lossy(paths[i]);
                                // An incomplete lookup proves nothing about
                                // the paths it did not return: ask for each.
                                let gone = if stat.found.contains_key(paths[i]) {
                                    Ok(false)
                                } else if stat.complete {
                                    Ok(true)
                                } else {
                                    self.exists(&key).map(|e| !e)
                                };
                                results[i] = Some(match gone {
                                    Ok(true) => Ok(()),
                                    Ok(false) => Err(anyhow!(
                                        "{key} is still there after rclone delete ({detail})"
                                    )),
                                    Err(e) => Err(anyhow!(
                                        "could not confirm {key} is gone after rclone delete \
                                         ({detail}): {e:#}"
                                    )),
                                });
                            }
                        }
                    }
                }
            }
        }
        results
            .into_iter()
            .map(|r| r.expect("every path has a result"))
            .collect()
    }
}

type CatDone = Pin<Box<dyn Future<Output = (io::Result<ExitStatus>, String, String)> + Send>>;

/// The stdout of `rclone cat`; at its end, fails the read when rclone
/// exited non-zero, so a failed download never looks like a short file.
struct CatReader {
    stdout: ChildStdout,
    done: Option<CatDone>,
}

impl AsyncRead for CatReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.stdout).poll_read(cx, buf) {
            Poll::Ready(Ok(())) if buf.filled().len() == before => {}
            other => return other,
        }
        // End of stdout: wait for rclone and check how it exited.
        let Some(done) = self.done.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let (status, err, key) = std::task::ready!(done.as_mut().poll(cx));
        self.done = None;
        match status {
            Ok(s) if s.success() => Poll::Ready(Ok(())),
            Ok(s) => Poll::Ready(Err(io::Error::other(format!(
                "rclone cat {key} failed ({s}): {}",
                err.trim()
            )))),
            Err(e) => Poll::Ready(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `rclone lsjson -R --files-only --hash --hash-type md5 --hash-type
    /// sha1` output recorded from rclone v1.75.0 on a local directory, plus
    /// a directory line, an unknown-size object and an empty hash.
    const RECORDED: &str = r#"[
{"Path":"a.jpg","Name":"a.jpg","Size":5,"MimeType":"image/jpeg","ModTime":"2026-12-29T14:00:16.099537031-08:00","IsDir":false,"Hashes":{"md5":"5d41402abc4b2a76b9719d911017c592","sha1":"aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d"}},
{"Path":"sub","Name":"sub","Size":-1,"MimeType":"inode/directory","ModTime":"2026-12-29T14:00:16-08:00","IsDir":true},
{"Path":"doc.gdoc","Name":"doc.gdoc","Size":-1,"MimeType":"application/vnd.google-apps.document","ModTime":"2026-12-29T14:00:16Z","IsDir":false,"ID":"1abc"},
{"Path":"sub/b.txt","Name":"b.txt","Size":10,"MimeType":"text/plain; charset=utf-8","ModTime":"2026-12-29T14:00:16.099537031-08:00","IsDir":false,"ID":"obj-7","Hashes":{"md5":"B7C7A19FF9841101A57B7867181D267E","sha1":""}}
]"#;

    fn parse_all(text: &str, root: &str) -> Vec<Result<Entry, Skip>> {
        text.lines()
            .filter_map(|l| match parse_line(l).unwrap() {
                Line::Frame => None,
                Line::Item(item) => Some(to_entry("cloud", root, &Provenance::Live, item)),
            })
            .collect()
    }

    #[test]
    fn test_recorded_lsjson_parses_into_entries() {
        let items = parse_all(RECORDED, "photos:2024");
        assert_eq!(items.len(), 4);
        let a = items[0].as_ref().unwrap();
        assert_eq!(a.key(), "photos:2024/a.jpg");
        assert_eq!(a.size, 5);
        assert_eq!(a.mime.as_deref(), Some("image/jpeg"));
        assert_eq!(
            a.mtime.unwrap().to_string(),
            "2026-12-29T22:00:16.099537031Z"
        );
        assert_eq!(a.hashes[&HashKind::Md5], "5d41402abc4b2a76b9719d911017c592");
        assert_eq!(
            a.hashes[&HashKind::Sha1],
            "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d"
        );
        assert_eq!(items[1], Err(Skip::Dir));
        assert_eq!(items[2], Err(Skip::UnknownSize));
        let b = items[3].as_ref().unwrap();
        assert_eq!(b.key(), "photos:2024/sub/b.txt");
        assert_eq!(b.id.as_deref(), Some("obj-7"));
        // Lowercased; the empty SHA-1 is dropped.
        assert_eq!(
            b.hashes.iter().collect::<Vec<_>>(),
            vec![(
                &HashKind::Md5,
                &"b7c7a19ff9841101a57b7867181d267e".to_string()
            )]
        );
        assert_eq!(b.to_row().object_id.as_deref(), Some("obj-7"));
    }

    #[test]
    fn test_garbage_line_is_an_error() {
        assert!(parse_line("{not json").is_err());
        assert!(matches!(parse_line("  ]  ").unwrap(), Line::Frame));
    }

    #[test]
    fn test_keys_join_root_and_path() {
        assert_eq!(join_key("remote:", "a/b"), "remote:a/b");
        assert_eq!(join_key("remote:/", "a"), "remote:/a");
        assert_eq!(join_key("remote:dir", "a"), "remote:dir/a");
        assert_eq!(join_key(":local:/data", "a"), ":local:/data/a");
        assert_eq!(join_key("/", "a"), "/a");
    }

    #[test]
    fn test_root_normalization() {
        assert_eq!(normalize_root("remote:dir/").unwrap(), "remote:dir");
        assert_eq!(normalize_root("remote:dir//").unwrap(), "remote:dir");
        assert_eq!(normalize_root("remote:").unwrap(), "remote:");
        assert_eq!(normalize_root("remote:/").unwrap(), "remote:/");
        assert_eq!(normalize_root("/").unwrap(), "/");
        assert!(normalize_root("  ").is_err());
    }

    #[test]
    fn test_remote_prefix_and_relative_keys() {
        assert_eq!(remote_prefix("photos:2024/a.jpg"), "photos:");
        assert_eq!(remote_prefix(":local:/data/a"), ":local:");
        assert_eq!(remote_prefix("/plain/path"), "");
        let src = |root: &str| RcloneSource {
            name: "cloud".into(),
            root: root.into(),
            hashes: vec![],
            rclone: Rclone {
                bin: "rclone".into(),
                config_file: None,
                extra_args: vec![],
            },
            read_write: false,
            provenance: Provenance::Live,
            phash: false,
            exclude: vec![],
        };
        assert_eq!(
            src("photos:").relative(b"photos:a/b.jpg").unwrap(),
            "a/b.jpg"
        );
        assert_eq!(
            src("photos:2024").relative(b"photos:2024/b.jpg").unwrap(),
            "b.jpg"
        );
        assert!(src("photos:2024").relative(b"photos:2024b/x").is_err());
        assert!(src("photos:2024").relative(b"other:2024/x").is_err());
        assert!(src("photos:").relative(b"photos:").is_err());
        // Read-only by default: no mutator.
        assert!(src("photos:").mutator().is_none());
        assert!(!src("photos:").caps().can_mutate);
        let rw = src("photos:").with_read_write(true);
        assert!(rw.mutator().is_some() && rw.caps().can_mutate);
        assert!(!fits_in_list("a\nb") && fits_in_list("a b*"));
        // An archive root never becomes read-write.
        let zip = src(":archive:photos:t.zip").with_read_write(true);
        assert!(zip.mutator().is_none() && !zip.caps().can_mutate);
        assert_eq!(zip.kind(), "archive");
    }

    #[test]
    fn test_extra_args_refuse_filters_and_log_flags() {
        let a = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(check_extra_args(&a(&["--drive-skip-shortcuts", "--checkers", "16"])).is_ok());
        assert!(check_extra_args(&a(&["-v", "--fast-list"])).is_ok());
        for bad in [
            "--exclude",
            "--max-age=7d",
            "--files-from-raw",
            "--log-level",
            "--log-file=/tmp/x",
            "-q",
            "-vq",
            "--config",
        ] {
            let err = check_extra_args(&a(&[bad, "x"])).unwrap_err();
            assert!(err.to_string().contains(bad), "{bad}: {err}");
        }
    }

    #[test]
    fn test_global_rclone_filter_env_is_refused() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(check_env(env(&[])).is_ok());
        assert!(check_env(env(&[("RCLONE_EXCLUDE", "")])).is_ok());
        assert!(check_env(env(&[("RCLONE_CHECKERS", "16")])).is_ok());
        assert!(check_env(env(&[("RCLONE_LOG_LEVEL", "info")])).is_ok());
        let err = check_env(env(&[("RCLONE_EXCLUDE", "/Personal Vault/**")])).unwrap_err();
        assert!(err.to_string().contains("exclude = [...]"), "{err}");
        assert!(check_env(env(&[("RCLONE_MAX_AGE", "7d")])).is_err());
        assert!(check_env(env(&[("RCLONE_LOG_LEVEL", "CRITICAL")])).is_err());
        assert!(check_env(env(&[("RCLONE_LOG_FILE", "/tmp/l")])).is_err());
    }

    #[test]
    fn test_error_lines_are_recognized() {
        assert!(is_error_line(
            "2026/12/30 12:00:00 ERROR : Photos/2019: error listing: googleapi: Error 403"
        ));
        assert!(is_error_line(
            "2026/12/30 12:00:00 ERROR : gdrive: search result INCOMPLETE"
        ));
        assert!(is_error_line(
            r#"{"time":"2026-12-30T12:00:00Z","level":"error","msg":"error listing: x"}"#
        ));
        assert!(!is_error_line(
            "2026/12/30 12:00:00 NOTICE: Photos: Duplicate object found"
        ));
        assert!(!is_error_line(
            "2026/12/30 12:00:00 INFO  : Transferred: 0 B / 0 B, -, 0 B/s, ETA -"
        ));
    }

    /// A fake rclone: answers `version`, records its arguments, lists
    /// `a.jpg`, and for lsjson prints `stderr` and exits with `code`.
    fn fake_rclone(dir: &Path, stderr: &str, code: i32) -> PathBuf {
        let bin = dir.join("rclone");
        let log = dir.join("args.log");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 case \"$*\" in *version*) echo 'rclone v1.76.1'; exit 0;; esac\n\
                 echo '['\n\
                 echo '{{\"Path\":\"a.jpg\",\"Size\":3,\"IsDir\":false,\"Hashes\":{{\"md5\":\"ab\"}}}}'\n\
                 echo ']'\n\
                 printf '%s\\n' '{stderr}' >&2\n\
                 exit {code}\n",
                log = log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn fake_source(bin: &Path) -> RcloneSource {
        let rclone = Rclone::with_bin(bin, None)
            .unwrap()
            .with_extra_args(vec!["--drive-skip-shortcuts".into()])
            .unwrap();
        RcloneSource::new("gdrive", "gdrive:Photos", vec![HashKind::Md5], rclone)
            .unwrap()
            .with_exclude(vec!["/Personal Vault/**".into()])
    }

    /// DoD (P21): exit 0 with an ERROR line is an incomplete listing: the
    /// rows of the earlier scan stay. The extra flags reach every call,
    /// the exclude only the listing.
    #[tokio::test]
    async fn test_listing_with_logged_error_and_exit_0_prunes_nothing() {
        use crate::db::DB;
        use crate::storage::scan_source;
        let dir = tempfile::tempdir().unwrap();
        let db = DB::open_in_memory().unwrap();
        let mut seed = db
            .source_bucket("gdrive", "rclone")
            .unwrap()
            .begin_scan(Some(Path::new("gdrive:Photos")))
            .unwrap();
        seed.put(Entry::new("gdrive", "gdrive:Photos/old.jpg", 5).to_row())
            .unwrap();
        seed.finish().unwrap();

        let (ok_dir, err_dir) = (dir.path().join("ok"), dir.path().join("err"));
        std::fs::create_dir(&ok_dir).unwrap();
        std::fs::create_dir(&err_dir).unwrap();
        let ok = fake_source(&fake_rclone(&ok_dir, "2026/12/30 NOTICE: fine", 0));
        let src = fake_source(&fake_rclone(
            &err_dir,
            "2026/12/30 12:00:00 ERROR : Photos/2019: error listing: googleapi: Error 500",
            0,
        ));
        let err = scan_source(&src, &db).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("logged 1 errors") && msg.contains("#10791"),
            "{msg}"
        );
        let keys = |db: &DB| -> Vec<String> {
            let rows = db.bucket("gdrive").unwrap().all().unwrap();
            rows.iter().map(|r| r.key()).collect()
        };
        assert_eq!(keys(&db), ["gdrive:Photos/a.jpg", "gdrive:Photos/old.jpg"]);

        let args = std::fs::read_to_string(err_dir.join("args.log")).unwrap();
        let lsjson: Vec<&str> = args.lines().filter(|l| l.contains("lsjson")).collect();
        assert!(!lsjson.is_empty(), "{args}");
        for line in &lsjson {
            assert!(
                line.contains("--drive-skip-shortcuts")
                    && line.contains("--exclude /Personal Vault/**")
                    && line.ends_with("gdrive:Photos"),
                "{line}"
            );
        }
        assert!(
            args.lines()
                .filter(|l| l.contains("version"))
                .all(|l| !l.contains("--exclude")),
            "{args}"
        );

        // A clean listing prunes the row it no longer contains.
        assert_eq!(scan_source(&ok, &db).await.unwrap().pruned, 1);
        assert_eq!(keys(&db), ["gdrive:Photos/a.jpg"]);
    }

    #[test]
    fn test_version_parsing() {
        assert_eq!(
            parse_version("rclone v1.75.0\n- os/version: nixos\n"),
            Some((1, 75))
        );
        assert_eq!(
            parse_version("rclone v1.76.0-beta.9000.abc\n"),
            Some((1, 76))
        );
        assert_eq!(parse_version("something else"), None);
        assert!((1, 71) < MIN_VERSION && (1, 72) >= MIN_VERSION && (2, 0) > MIN_VERSION);
    }

    #[test]
    fn test_default_hash_choice() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // The local backend supports many; only MD5 is listed (cost).
        assert_eq!(
            default_hashes(&s(&["sha1", "whirlpool", "md5", "sha256"])),
            vec![HashKind::Md5]
        );
        assert_eq!(default_hashes(&s(&["SHA1", "crc32"])), vec![HashKind::Sha1]);
        assert_eq!(
            default_hashes(&s(&["quickxor"])),
            vec![HashKind::Other("quickxor".into())]
        );
        assert!(default_hashes(&[]).is_empty());
    }

    #[test]
    fn test_lsjson_args_name_every_hash_type() {
        let src = RcloneSource {
            name: "cloud".into(),
            root: "photos:".into(),
            hashes: vec![HashKind::Md5, HashKind::Sha1],
            rclone: Rclone {
                bin: "rclone".into(),
                config_file: None,
                extra_args: vec![],
            },
            read_write: false,
            provenance: Provenance::Live,
            phash: false,
            exclude: vec![],
        };
        assert_eq!(
            src.lsjson_args(),
            [
                "lsjson",
                "-R",
                "--files-only",
                "--hash",
                "--hash-type",
                "md5",
                "--hash-type",
                "sha1",
                "photos:"
            ]
        );
        assert_eq!(src.scan_root(), None);
        let hashless = RcloneSource {
            hashes: vec![],
            root: "photos:2024".into(),
            ..src
        };
        assert!(!hashless.lsjson_args().contains(&"--hash".to_string()));
        assert_eq!(hashless.scan_root(), Some(Path::new("photos:2024")));
    }
}
