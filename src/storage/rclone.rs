//! Remotes reached through the `rclone` binary: [`RcloneSource`].
//!
//! rclone owns all cloud authentication and access (plan 002 D4); this
//! module only runs it. Listing is `rclone lsjson -R --files-only` with the
//! provider's own hashes (`--hash` with explicit `--hash-type`s: plain
//! `--hash` makes the local backend compute every algorithm it knows, about
//! 15x slower, see `docs/rclone-analysis-2026.md`). `lsjson --hash` never
//! downloads, so on backends without hashes entries arrive with none: those
//! files "need download" and are counted, not fetched.
//!
//! Index key scheme: an entry's path is the full rclone path of the object,
//! `<root>/<Path>` (`photos:2024/a.jpg`, `:local:/data/a.jpg`), so `open`
//! (and P5's mutations) pass the key to rclone unchanged, and the root is
//! the pruning prefix of a scan.

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::task::{Context as TaskContext, Poll};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, ReadBuf};
use tokio::process::{ChildStdout, Command};
use tracing::{debug, info, warn};

use crate::config::RcloneConfig;
use crate::storage::{Caps, Entry, EntryStream, HashKind, Reader, Source};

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

/// How to run rclone: the binary and the config file.
#[derive(Debug, Clone)]
pub struct Rclone {
    bin: PathBuf,
    config_file: Option<PathBuf>,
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
        let rclone = Self {
            bin: bin.into(),
            config_file,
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

    /// Arguments every invocation gets: never prompt, and the config file.
    fn base_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--ask-password=false".into()];
        if let Some(config) = &self.config_file {
            args.push("--config".into());
            args.push(config.into());
        }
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

    /// Run a short command to completion and return its stdout.
    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.std_command().args(args).output().map_err(|e| {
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
        })?;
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
}

/// The entry for one lsjson item. Empty hash values (a hash the backend
/// could not read for this object) are dropped.
fn to_entry(source: &str, root: &str, item: LsjsonItem) -> Result<Entry, Skip> {
    if item.is_dir {
        return Err(Skip::Dir);
    }
    let size = u64::try_from(item.size).map_err(|_| Skip::UnknownSize)?;
    let mut entry = Entry::new(source, join_key(root, &item.path).into_bytes(), size);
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

/// A remote (or a path inside one) listed through rclone. Read-only until
/// P5 adds a [`crate::storage::Mutator`] for remotes the user marks
/// read-write.
pub struct RcloneSource {
    name: String,
    root: String,
    hashes: Vec<HashKind>,
    rclone: Rclone,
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
        Ok(Self {
            name: name.into(),
            root,
            hashes,
            rclone,
        })
    }

    /// The source described by one `[[rclone]]` config entry.
    pub fn from_config(config: &RcloneConfig) -> Result<Self> {
        let rclone = Rclone::new(config.config_file.clone())?;
        let hashes = config
            .hash_types
            .iter()
            .map(|h| HashKind::parse(h))
            .collect();
        Self::new(config.name.clone(), &config.remote, hashes, rclone)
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
        args.push(self.root.clone());
        args
    }

    /// Run lsjson and send its entries; a final `Err` when rclone fails.
    async fn produce(
        name: String,
        root: String,
        mut cmd: Command,
        tx: tokio::sync::mpsc::Sender<Result<Entry>>,
    ) {
        let result = Self::produce_inner(&name, &root, &mut cmd, &tx).await;
        if let Err(e) = result {
            let _ = tx.send(Err(e)).await;
        }
    }

    async fn produce_inner(
        name: &str,
        root: &str,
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
        while let Some(line) = lines.next_line().await? {
            let Line::Item(item) = parse_line(&line)? else {
                continue;
            };
            match to_entry(name, root, item) {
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
            }
        }
        let status = child.wait().await?;
        let tail = stderr_task.await.unwrap_or_default();
        if !status.success() {
            // Non-zero means some directories were not listed: the listing
            // is incomplete, so the scan must not prune.
            bail!(
                "rclone lsjson {root} failed ({status}) after {listed} entries: {}",
                tail.join("\n")
            );
        }
        if unknown_size > 0 {
            warn!("{root}: skipped {unknown_size} objects of unknown size");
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

/// The last [`STDERR_TAIL`] lines of a child's stderr.
async fn read_tail(stderr: impl AsyncRead + Unpin) -> Vec<String> {
    let mut lines = BufReader::new(stderr).lines();
    let mut tail = std::collections::VecDeque::with_capacity(STDERR_TAIL);
    while let Ok(Some(line)) = lines.next_line().await {
        if tail.len() == STDERR_TAIL {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    tail.into()
}

#[async_trait]
impl Source for RcloneSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> &'static str {
        "rclone"
    }

    fn caps(&self) -> Caps {
        Caps {
            hashes: self.hashes.clone(),
            can_open: true,
            can_mutate: false,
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
        tokio::spawn(Self::produce(self.name.clone(), self.root.clone(), cmd, tx));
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
                Line::Item(item) => Some(to_entry("cloud", root, item)),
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
            },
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
