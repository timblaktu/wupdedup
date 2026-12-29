# wupdedup Architecture

This describes the code as it is. Planned work is listed under [Roadmap](#roadmap) at the end.

## Layers

```
wupdedup (bin, src/main.rs)  ──► CLI: scan / dedupe / stats, config + CLI overrides
└─ wupdedup (lib, src/lib.rs)
   ├─ config     ──► defaults < config files < WUPDEDUP_* env; CLI applied by main.rs
   ├─ storage    ──► StorageStrategy trait; local scanner; SmugMug (mock works, real client incomplete)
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
#[async_trait]
pub trait StorageStrategy: Send + Sync {
    async fn scan_tree(&self, context: &mut StorageStrategyContext) -> Result<()>;
    fn name(&self) -> &str;
}
```

`StorageStrategyContext` holds the strategy, the source (bucket) name, an optional index `Bucket` and the file/node counts of the last scan. `load_storage_strategy_contexts(&Config)` builds one context per configured source; the bucket names are `local` and `smugmug`.

- `local.rs` (`LocalStrategy`): canonicalizes the root, refuses a root that overlaps one already indexed in the bucket, walks the tree with `walkdir` (no symlink following; only regular files by `lstat` type), hashes files in parallel with rayon (BLAKE3, 64 KiB reads), detects the MIME type, and writes rows through a `ScanWriter`. `FileInfo` is the record the dedupe engine works with (path, size, MIME, BLAKE3 hex, mtime); it converts to and from index rows.
- `smugmug.rs` (`SmugMugStrategy`): raw `reqwest` client for the SmugMug v2 API. Authentication is a placeholder (no OAuth 1.0a signing), so real requests fail; errors are returned, never replaced by fake data. Images are stored with their `ArchivedMD5` as an `md5` digest when present.
- `smugmug_mock.rs` (`MockSmugMugStrategy`): used when `smugmug.mock_mode = true`; generates 3 albums with 16 images, no network.

### Index (`src/db/`)

A rebuildable cache of file metadata and digests in one SQLite file (`rusqlite` with bundled SQLite). Rationale: `docs/index-store-options-2026.md`.

- Schema (`schema.sql`): `sources` (one per bucket), `scans` (one per scan run, with its root), `files` (raw path bytes, size, mtime, dev, inode, MIME, `seen_scan`), `hashes` (`algo`, digest; several per file). `ON DELETE CASCADE` from sources to files to hashes.
- Versioning: `PRAGMA application_id` + `user_version`. A mismatch, or a file from the earlier redb-based versions, fails with "Index format changed: ... delete <path> and rescan".
- Writes: one connection per process. A scan writes through `ScanWriter`, which commits in batches and, on `finish()`, deletes the rows under its root that the scan did not see (`seen_scan` pruning). `Bucket::put` writes a single row (tests, small sources).
- Reads: `stats` and `dedupe` open the file with `Mode::ReadOnly` and never create it. `Bucket::duplicate_groups()` is `GROUP BY algo, digest, size HAVING count(*) > 1`, scoped to one bucket. `find_by_hash`, `find_by_size`, `find_duplicates`, `get`, `all` and `count` serve tests and future callers.
- `DB::open_in_memory()` gives tests and benches an index without a file.

### Dedupe engine (`src/dedupe/mod.rs`)

`DedupeEngine::new(strategy, dry_run).process_duplicates(&[FileInfo])` keeps `files[0]` (main.rs sorts each group by path) and handles the rest:

1. Safety gate, also in dry runs: the kept file is checked once per group (regular file by `lstat`, size and mtime as scanned, re-hash matches). Each duplicate gets the same full check, the kept file's metadata is re-checked, the two must be different files (`(dev, inode)` on Unix), and their scanned hashes must agree. A failure refuses that duplicate; the reason is reported in `DedupeResult::refused`.
2. Action:
   - Delete: remove the duplicate.
   - Move: rename into the target directory; a name collision gets a timestamp suffix.
   - Archive: like Move, but keeps the duplicate's directory structure under the target.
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
  -> load_storage_strategy_contexts -> DB::init(db_file) -> db.bucket(name) per context
  -> context.scan_tree():
       local: canonicalize root -> overlap check -> walkdir (regular files)
              -> rayon: BLAKE3 + MIME per file -> ScanWriter batched puts -> finish (prune unseen)
```

Dedupe:

```
main.rs: DB::open(db_file, ReadOnly) -> for each source: bucket.duplicate_groups()
  -> print report
  -> with --strategy: rows -> FileInfo (skip rows that are not local files or no longer exist)
       -> sort by path -> DedupeEngine::process_duplicates (gate, then action unless dry run / no --yes)
  -> summary; non-zero exit on failed actions
```

## Concurrency

The CLI runs on a tokio runtime, but the local scan is synchronous inside `scan_tree`: `walkdir` lists the tree, rayon hashes in parallel, and one connection writes. The SmugMug client is async (`reqwest`). The `DB` handle is shared behind a mutex; buckets from separate threads can write concurrently (serialized by the connection).

## Roadmap

Not implemented; see `docs/direction-decision-2026.md` and `docs/review-2026.md` §7 for detail.

- A `Source` abstraction replacing `StorageStrategy`: typed entries, several digests per file (MD5 alongside BLAKE3 in one read), and an optional mutation capability so dedupe asks the source instead of calling `std::fs`.
- Remote sources through rclone (including SmugMug) and archive files as sources; cross-source matching by `(size, md5)`.
- Plan/apply: write intended actions to a reviewable plan file and apply it later, with an action journal.
- Scan pipeline: stream entries into hashing, skip unchanged `(size, mtime)` on rescan.
- Near-duplicate detection for photos (perceptual hashing).
