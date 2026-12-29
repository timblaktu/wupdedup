# wupdedup Architecture

This describes the code as it is. Planned work is listed under [Roadmap](#roadmap) at the end.

## Layers

```
wupdedup (bin, src/main.rs)  ──► CLI: scan / dedupe / stats, config + CLI overrides
└─ wupdedup (lib, src/lib.rs)
   ├─ config     ──► defaults < config files < WUPDEDUP_* env; CLI applied by main.rs
   ├─ storage    ──► Source trait + scan loop; LocalSource; RcloneSource; SmugMug (mock works, real client incomplete)
   ├─ db         ──► SQLite index: sources, scans, files, hashes
   ├─ dedupe     ──► safety gate + delete / move / archive / symlink
   ├─ content    ──► MIME type detection (infer + extension fallback)
   ├─ logging    ──► tracing subscriber setup
   └─ profiler   ──► --profile: total run time
```

The binary is a thin layer over the library crate; tests, benches and `main.rs` all use the same `wupdedup::...` modules.

## Modules

### CLI (`src/main.rs`)

clap derive parser with three commands:

- `scan [--local PATH] [--smugmug]`: scan every configured source (`--local` sets the local root). Also the default when no command is given.
- `dedupe [--show-only] [--strategy S] [--target-dir D] [--yes] [--dry-run]`: report duplicate groups per source; with a strategy, run the dedupe engine. Without `--yes` or with `--dry-run` nothing is changed.
- `stats`: file count per source.

Global options `--db-file`, `--log-level` and `--profile` override the loaded config only when given. Logging is initialized after the config is loaded.

### Configuration (`src/config/mod.rs`)

`Config { log_level, db_file, profile: { enabled }, local: Option<{ root_path }>, smugmug: Option<{ api_key, api_secret, access_token, access_token_secret, user_nickname, mock_mode }> }`.

`Config::load()` loads `.env` from the current directory into the process environment, then calls `Config::load_from(".", None)`, which layers (lowest first): built-in defaults (`DEFAULT_DB_FILE = "wupdedup.db"`), optional `config.*` and `config.local.*` files, and `WUPDEDUP_*` environment variables. After the prefix, `__` separates nesting levels (`WUPDEDUP_LOCAL__ROOT_PATH` -> `local.root_path`). `load_from` accepts an explicit environment map so tests never touch the process environment.

### Storage (`src/storage/`)

```rust
pub struct Entry { source: String, path: Vec<u8>, id: Option<String>, size: u64,
                   mtime: Option<Timestamp>, hashes: BTreeMap<HashKind, String>,
                   mime: Option<String>, provenance: Provenance, dev_inode: Option<(u64, u64)> }

#[async_trait]
pub trait Source: Send + Sync {
    fn name(&self) -> &str;                 // bucket name
    fn kind(&self) -> &'static str;         // stored in sources.kind
    fn caps(&self) -> Caps;                 // hashes listed, can_open, can_mutate, local_paths
    fn scan_root(&self) -> Option<&Path>;   // prune scope (None: whole source)
    fn list(&self) -> EntryStream<'_>;      // BoxStream<Result<Entry>>; never writes the index
    async fn open(&self, path: &[u8]) -> Result<Reader>;
    fn mutator(&self) -> Option<&dyn Mutator>;
}
pub trait Mutator: Send + Sync {
    fn delete(&self, path: &[u8]) -> Result<()>;
    fn move_to(&self, from: &[u8], to: &[u8]) -> Result<()>;  // never overwrites
}
```

Sources only list and read. `scan::scan_source(&dyn Source, &DB)` is the one place a listing reaches the index: it opens the bucket with `DB::source_bucket(name, kind)` (refusing a bucket of another kind), refuses a scan root that overlaps one already indexed in the bucket, writes each entry through a `ScanWriter`, and prunes unseen rows only when the listing ended without error. An `Err` item in the stream means the listing is incomplete: the rows seen so far are kept, nothing is pruned, the scan is marked aborted and the error is returned. `load_sources(&Config)` builds one source per configured section; the bucket names are `local`, `smugmug` and the `name` of each `[[rclone]]` table. `HashKind` uses rclone's algorithm names (`blake3`, `md5`, `sha1`, `sha256`, others verbatim).

- `local.rs` (`LocalSource`): canonicalizes the root at construction, walks the tree with `walkdir` on its own thread (no symlink following; only regular files by `lstat` type), hashes files in parallel with rayon (BLAKE3 + MD5 + SHA-1 in one read, `hash.rs`), detects the MIME type, records `(dev, inode)`, and streams entries over a bounded channel. `LocalFs` is the local `Mutator`. `FileInfo` is the record the dedupe engine works with (path, size, MIME, BLAKE3 hex, mtime), rebuilt from index rows.
- `rclone.rs` (`RcloneSource`, `Rclone`): runs the `rclone` binary (from `WUPDEDUP_RCLONE` or PATH; the Nix package wraps a pinned one onto PATH), checks it is >= 1.72 at construction, and always passes `--ask-password=false` and the configured `--config`. `list` streams `rclone lsjson -R --files-only --hash --hash-type ...` line by line from a tokio task; explicit hash types are required because plain `--hash` makes the local backend compute every algorithm (`docs/rclone-analysis-2026.md`). With no `hash_types` configured, the first of md5, sha1, sha256 that `rclone backend features` reports is used. A non-zero rclone exit becomes a final `Err` (incomplete listing, no pruning). Keys are full rclone paths (`remote:dir/file`), so the root is the pruning prefix and keys go back to rclone unchanged; a bare `remote:` root scans the whole bucket. Files without a provider hash are counted as needing a download (not fetched yet); objects of unknown size (-1) are skipped. `open` is `rclone cat`, and the read fails when rclone exits non-zero. Read-only: `mutator()` is None until plan/apply adds rclone mutations.
- `smugmug.rs` (`SmugMugSource`): raw `reqwest` client for the SmugMug v2 API, to be retired for rclone (plan 002 P6). Authentication is a placeholder (no OAuth 1.0a signing), so real requests fail; errors are returned, never replaced by fake data. The listing is all or nothing; images carry their id and their `ArchivedMD5` as an `md5` digest when present.
- `smugmug_mock.rs` (`MockSmugMugSource`): used when `smugmug.mock_mode = true`; lists 3 albums with 16 images, no network.

### Index (`src/db/`)

A rebuildable cache of file metadata and digests in one SQLite file (`rusqlite` with bundled SQLite). Rationale: `docs/index-store-options-2026.md`.

- Schema (`schema.sql`, `user_version` 2): `sources` (one per bucket, with the `kind` of source that scans it), `scans` (one per scan run, with its root), `files` (raw path bytes, size, mtime, dev, inode, MIME, provider object id, provenance, `seen_scan`), `hashes` (`algo`, digest; several per file). `ON DELETE CASCADE` from sources to files to hashes.
- Versioning: `PRAGMA application_id` + `user_version`. A mismatch, or a file from the earlier redb-based versions, fails with "Index format changed: ... delete <path> and rescan".
- Writes: one connection per process. A scan writes through `ScanWriter`, which commits in batches and, on `finish()`, deletes the rows under its root that the scan did not see (`seen_scan` pruning). `Bucket::put` writes a single row (tests, small sources).
- Reads: `stats` and `dedupe` open the file with `Mode::ReadOnly` and never create it. `Bucket::duplicate_groups()` is `GROUP BY algo, digest, size HAVING count(*) > 1`, scoped to one bucket, where each file counts only under its preferred algorithm (`PREFERRED_ALGOS`: blake3, sha256, sha1, md5, then others), so a file with three digests is in one group, not three. `DB::cross_source_groups()` groups by `(size, md5)` across buckets and keeps groups spanning at least two sources. `find_by_hash`, `find_by_size`, `find_duplicates`, `get`, `all` and `count` serve tests and future callers.
- `DB::open_in_memory()` gives tests and benches an index without a file.

### Dedupe engine (`src/dedupe/mod.rs`)

`DedupeEngine::new(strategy, dry_run).process_duplicates(&[FileInfo])` (or `with_mutator(..)`; default `LocalFs`) keeps `files[0]` (main.rs sorts each group by path) and handles the rest:

1. Safety gate, also in dry runs: the kept file is checked once per group (regular file by `lstat`, size and mtime as scanned, re-hash matches). Each duplicate gets the same full check, the kept file's metadata is re-checked, the two must be different files (`(dev, inode)` on Unix), and their scanned hashes must agree. A failure refuses that duplicate; the reason is reported in `DedupeResult::refused`.
2. Action:
   - Delete: `Mutator::delete` the duplicate.
   - Move: `Mutator::move_to` into the target directory; a name collision gets a timestamp suffix.
   - Archive: like Move, but keeps the duplicate's directory structure under the target; an existing file there is never replaced (the action fails).
   - Symlink (Unix): create an absolute symlink to the kept file next to the duplicate, then rename it over the duplicate (atomic).
3. `DedupeResult` counts deleted/moved/symlinked/archived/skipped/failed and the space freed. main.rs exits non-zero when any action failed.

### Supporting modules

- `content/mod.rs`: `get_type(path)` reads the first 512 bytes and asks `infer`; falls back to a small extension table, then `application/octet-stream`.
- `logging.rs`: `parse_level` + `init`, a `tracing_subscriber` fmt layer with an `EnvFilter` (`RUST_LOG` wins over the configured level).
- `profiler/mod.rs`: when enabled, logs the total duration of a scan.

## Data flow

Scan:

```
main.rs: Config::load + CLI overrides
  -> load_sources -> DB::init(db_file) -> scan_source(source, db) per source:
       source_bucket(name, kind) -> overlap check -> begin_scan(root)
       -> source.list() stream:
            local: walkdir thread (regular files) -> rayon: BLAKE3+MD5+SHA-1 + MIME per file -> channel
       -> ScanWriter batched puts -> finish (prune unseen) | on Err item: abort (keep rows, no prune)
```

Dedupe:

```
main.rs: DB::open(db_file, ReadOnly) -> for each source: bucket.duplicate_groups()
  -> print report; then db.cross_source_groups() (size + MD5, report only)
  -> with --strategy, buckets of kind 'local' only: rows -> FileInfo (skip rows that no longer exist)
       -> sort by path -> DedupeEngine::process_duplicates (gate, then action unless dry run / no --yes)
  -> summary; non-zero exit on failed actions
```

## Concurrency

The CLI runs on a tokio runtime. `LocalSource::list` walks on a plain thread and hashes on the rayon pool, sending entries over a bounded tokio channel; the async scan loop consumes the stream and one connection writes. `RcloneSource::list` reads rclone's stdout on a tokio task (the child is killed when the stream is dropped). `Mutator` is synchronous. The SmugMug client is async (`reqwest`). The `DB` handle is shared behind a mutex; buckets from separate threads can write concurrently (serialized by the connection).

## Roadmap

Not implemented; see `docs/direction-decision-2026.md` and `docs/review-2026.md` §7 for detail.

- SmugMug through rclone (PR #9963), rclone mutations for remotes marked read-write, and archive files as sources.
- Plan/apply: write intended actions to a reviewable plan file and apply it later, with an action journal.
- Scan pipeline: stream entries into hashing, skip unchanged `(size, mtime)` on rescan.
- Near-duplicate detection for photos (perceptual hashing).
