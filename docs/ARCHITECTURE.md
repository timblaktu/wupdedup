# wupdedup Architecture

This describes the code as it is. Planned work is listed under [Roadmap](#roadmap) at the end.

## Layers

```
wupdedup (bin, src/main.rs)  ──► CLI: scan / dedupe / plan / apply / stats, config + CLI overrides
└─ wupdedup (lib, src/lib.rs)
   ├─ config     ──► defaults < config files < WUPDEDUP_* env; CLI applied by main.rs
   ├─ storage    ──► Source trait + scan loop; LocalSource; RcloneSource (+ Mutator when read_write); ArchiveSource (zips, read-only); SmugMug (mock works, real client incomplete)
   ├─ db         ──► SQLite index: sources, scans, files, hashes, captures, phashes, content_aliases
   ├─ media      ──► capture time + camera of photos/videos (nom-exif), read during scans
   ├─ similarity ──► review-only groups: same moment (stage 0), similar images by pHash + BK-tree (stage 1)
   ├─ plan       ──► plan JSON (groups, evidence, stable action ids, review[]) + apply (gate, execute)
   ├─ journal    ──► separate SQLite file: one row per (plan id, action id), resume + undo data
   ├─ dedupe     ──► strategies, local safety gate, DedupeEngine (one group through plan/apply)
   ├─ content    ──► MIME type detection (infer + extension fallback)
   ├─ logging    ──► tracing subscriber setup
   └─ profiler   ──► --profile: total run time
```

The binary is a thin layer over the library crate; tests, benches and `main.rs` all use the same `wupdedup::...` modules.

## Modules

### CLI (`src/main.rs`)

clap derive parser with five commands:

- `scan [--local PATH] [--smugmug]`: scan every configured source (`--local` sets the local root). Also the default when no command is given.
- `dedupe [--show-only] [--strategy S] [--target-dir D] [--yes] [--dry-run]`: report duplicate groups per source; with a strategy, build the plan `plan` would write (in memory) and apply it. Without `--yes` or with `--dry-run` nothing is changed.
- `plan [--strategy S] [--target-dir D] [--out FILE]`: write the plan JSON (default strategy delete; default output stdout, with logs on stderr).
- `apply PLAN [--yes]`: re-verify and execute the plan's actions, journaled. Without `--yes` it only reports.
- `stats`: file count per source.

Global options `--db-file`, `--journal-file`, `--log-level` and `--profile` override the loaded config only when given. Logging is initialized after the config is loaded.

### Configuration (`src/config/mod.rs`)

`Config { log_level, db_file, journal_file: Option, profile: { enabled }, local: Option<{ root_path }>, smugmug: Option<{ api_key, api_secret, access_token, access_token_secret, user_nickname, mock_mode }>, rclone: Vec<{ name, remote, hash_types, config_file, read_write, phash }>, archive: Vec<{ name, path: Option, remote: Option, provenance: Option, hash_types, config_file }>, similarity: { phash_threshold } }`. `similarity.phash_threshold` (default 8, at most 16) is the Hamming threshold of similar-image review groups; `[[rclone]] phash = true` lets scans download new images of that remote for their perceptual hash. An `[[archive]]` table sets exactly one of `path` (a local zip) and `remote` (a zip's rclone path). `Config::journal_path()` is `journal_file` or `<db_file>.journal.db`.

`Config::load()` loads `.env` from the current directory into the process environment, then calls `Config::load_from(".", None)`, which layers (lowest first): built-in defaults (`DEFAULT_DB_FILE = "wupdedup.db"`), optional `config.*` and `config.local.*` files, and `WUPDEDUP_*` environment variables. After the prefix, `__` separates nesting levels (`WUPDEDUP_LOCAL__ROOT_PATH` -> `local.root_path`). `load_from` accepts an explicit environment map so tests never touch the process environment.

### Storage (`src/storage/`)

```rust
pub struct Entry { source: String, path: Vec<u8>, id: Option<String>, size: u64,
                   mtime: Option<Timestamp>, hashes: BTreeMap<HashKind, String>,
                   mime: Option<String>, provenance: Provenance, dev_inode: Option<(u64, u64)>,
                   meta: Option<String> /* JSON object, e.g. a Takeout sidecar */,
                   capture: Option<Capture> /* EXIF / QuickTime capture time + camera */ }

#[async_trait]
pub trait Source: Send + Sync {
    fn name(&self) -> &str;                 // bucket name
    fn kind(&self) -> &'static str;         // stored in sources.kind
    fn caps(&self) -> Caps;                 // hashes listed, can_open, can_mutate, local_paths
    fn scan_root(&self) -> Option<&Path>;   // prune scope (None: whole source)
    fn list(&self) -> EntryStream<'_>;      // BoxStream<Result<Entry>>; never writes the index
    async fn open(&self, path: &[u8]) -> Result<Reader>;
    fn phash_images(&self) -> bool;         // scan hashes images via open (default false)
    fn mutator(&self) -> Option<&dyn Mutator>;
}
pub trait Mutator: Send + Sync {
    fn delete(&self, path: &[u8]) -> Result<()>;
    fn move_to(&self, from: &[u8], to: &[u8]) -> Result<()>;  // never overwrites
    fn delete_batch(&self, paths: &[&[u8]]) -> Vec<Result<()>>; // default: delete per path
}
```

Sources only list and read. `scan::scan_source(&dyn Source, &DB)` is the one place a listing reaches the index: it opens the bucket with `DB::source_bucket(name, kind)` (refusing a bucket of another kind), refuses a scan root that overlaps one already indexed in the bucket, writes each entry through a `ScanWriter`, and prunes unseen rows only when the listing ended without error; after a complete listing of a source whose `phash_images()` is true (local trees, local zips, `[[rclone]]` remotes with `phash = true`) it runs the image pass (`similarity::hash_source_images`, see Similarity) and returns its counts in `ScanReport.images`. An `Err` item in the stream means the listing is incomplete: the rows seen so far are kept, nothing is pruned, the scan is marked aborted and the error is returned. `load_sources(&Config)` builds one source per configured section; the bucket names are `local`, `smugmug` and the `name` of each `[[rclone]]` and `[[archive]]` table (several `[[archive]]` tables may share a name, e.g. the parts of one Takeout). `HashKind` uses rclone's algorithm names (`blake3`, `md5`, `sha1`, `sha256`, others verbatim).

- `local.rs` (`LocalSource`): canonicalizes the root at construction, walks the tree with `walkdir` on its own thread (no symlink following; only regular files by `lstat` type), hashes files in parallel with rayon (BLAKE3 + MD5 + SHA-1 in one read, `hash.rs`), detects the MIME type, records `(dev, inode)`, reads the capture metadata of photos and videos (`media::read_file`, only for `media::CAPTURE_EXTENSIONS`), and streams entries over a bounded channel. `LocalFs` is the local `Mutator`. `FileInfo` is the record the dedupe engine works with (path, size, MIME, BLAKE3 hex, mtime), rebuilt from index rows.
- `rclone.rs` (`RcloneSource`, `Rclone`): runs the `rclone` binary (from `WUPDEDUP_RCLONE` or PATH; the Nix package wraps a pinned one onto PATH), checks it is >= 1.72 at construction, and always passes `--ask-password=false` and the configured `--config`. `list` streams `rclone lsjson -R --files-only --hash --hash-type ...` line by line from a tokio task; explicit hash types are required because plain `--hash` makes the local backend compute every algorithm (`docs/rclone-analysis-2026.md`). With no `hash_types` configured, the first of md5, sha1, sha256 that `rclone backend features` reports is used. A non-zero rclone exit becomes a final `Err` (incomplete listing, no pruning). Keys are full rclone paths (`remote:dir/file`), so the root is the pruning prefix and keys go back to rclone unchanged; a bare `remote:` root scans the whole bucket. Files without a provider hash are counted as needing a download (not fetched yet); objects of unknown size (-1) are skipped. `open` is `rclone cat`, and the read fails when rclone exits non-zero. `stat_many(keys, hashes)` looks up a set of keys in one process (`lsjson -R --files-only --no-traverse --files-from-raw -`, paths on stdin, relative to the root): rclone asks the backend for each listed path instead of listing directories, and `complete` is false when rclone exited non-zero (then a missing key proves nothing). `RcloneSource` implements `Mutator`, but `mutator()` returns it only when the `[[rclone]]` table has `read_write = true`: `delete` = `rclone deletefile`; `move_to` = `lsjson --stat` on the target (exit 3/4 = not found, anything there = refuse), `rclone moveto --ignore-existing`, then the source must be gone; targets on another remote are refused; `delete_batch` = one `rclone delete --no-traverse --files-from-raw -` (the files-from filter matches the listed paths exactly: no globs, a listed directory is not a file and stays), then one `stat_many` of the same keys (a key still there failed; when that lookup is incomplete, keys it did not return are checked one by one with `lsjson --stat`). An empty list never reaches `rclone delete`. Keys with line breaks cannot go in the list and use `deletefile`.
- `archive.rs` (`ArchiveSource`, kind `archive`): one zip file, read with the pure-Rust `zip` crate (9.10, default features off: deflate via zlib-rs, deflate64; no bzip2/zstd/xz/AES, so no C code). A first pass reads the central directory and every `.json` member up to 1 MiB; a member whose JSON object has `photoTakenTime` or `creationTime` is a Google Takeout sidecar. Sidecars are not indexed: each is matched to the media member it describes (the name its file name points to, handling `.supplemental-metadata` and its truncations and `(N)` counters; else the sidecar's `title`; else the only media file in the same directory starting with the truncated base name; plus the match's `-edited` variant) and attached as the entry's `meta`: `{"sidecar": <member>, "takeout": <sidecar object>}` (`takeout_taken_time(meta)` reads `photoTakenTime`). The second pass hashes the media members on the rayon pool, each task with its own zip reader, streaming each member through BLAKE3 + MD5 + SHA-1 (nothing is extracted to disk; reading to the end also checks the stored CRC-32), adds the stored CRC-32 as a `crc32` digest, and detects the MIME type from the first 512 bytes. For members with a capture extension the reader keeps the first 256 KiB (`media::CAPTURE_PREFIX_LEN`) instead, and the capture metadata is parsed from that prefix (`media::read_bytes`): no second read, but metadata beyond the prefix (a video whose `moov` box is at the end, a HEIC whose Exif item sits far into `mdat`) is not found. mtime is the member's DOS time read as UTC; `dev_inode` is None. Key scheme: `<canonical zip path>!/<member name>`; the source strips exactly its own `<zip>!/` prefix, so `!/` elsewhere is never ambiguous. `scan_root` is `<zip path>!`, so a rescan prunes only that zip's members and parts of one export can share a bucket. An unreadable zip is an `Err` item (incomplete, no pruning); an unreadable member is logged and skipped. Provenance: `takeout:<date>` with the date from a `takeout-YYYYMMDDT...` file name, else the zip's mtime (UTC date); a configured label (`takeout`, `takeout:<date>`, `exporter:<tool>`) overrides it (`archive_provenance`, builders `with_label`/`with_provenance`). `caps().local_paths` is false (keys are not filesystem paths), `mutator()` is None. `open` streams the member from a thread over a channel.
- Zips in a cloud: `RcloneSource` on a root starting with `:archive:` (rclone's archive backend; `[[archive]] remote = ...` adds the prefix, `RcloneSource::from_archive_config`) is an archive source too: kind `archive`, never read-write (`with_read_write(true)` is ignored with a warning, an `[[rclone]]` table on such a root with `read_write = true` is refused), Takeout sidecars skipped by name (`is_sidecar_name`, no metadata: reading them would cost one download each), provenance `takeout:<date>` from the zip's name, else from its mtime (`rclone lsjson --stat`). The archive backend lists CRC-32 only, so cloud zip members match local zip members by `crc32` but need a download to match anything by MD5 (not done yet). `RcloneSource::with_provenance` tags entries of any rclone root. rclone entries never carry capture metadata: `lsjson` reads no file content, and an EXIF read would be one download per photo. Perceptual hashes of rclone files are opt-in (`phash = true`, `with_phash`): each new content is downloaded once through `open` (`rclone cat`), never for files listed without a digest.
- `smugmug.rs` (`SmugMugSource`): raw `reqwest` client for the SmugMug v2 API, to be retired for rclone (plan 002 P6). Authentication is a placeholder (no OAuth 1.0a signing), so real requests fail; errors are returned, never replaced by fake data. The listing is all or nothing; images carry their id and their `ArchivedMD5` as an `md5` digest when present.
- `smugmug_mock.rs` (`MockSmugMugSource`): used when `smugmug.mock_mode = true`; lists 3 albums with 16 images, no network.

### Index (`src/db/`)

A rebuildable cache of file metadata and digests in one SQLite file (`rusqlite` with bundled SQLite). Rationale: `docs/index-store-options-2026.md`.

- Schema (`schema.sql`, `user_version` 5): `sources` (one per bucket, with the `kind` of source that scans it: `local`, `rclone`, `archive`, `smugmug`), `scans` (one per scan run, with its root), `files` (raw path bytes, size, mtime, dev, inode, MIME, provider object id, provenance, `meta` JSON, `seen_scan`), `hashes` (`algo`, digest; several per file), `captures` (at most one per file: `kind` image/video, `time`, `subsec`, `utc_offset`, `make`, `model`, `serial`; indexed on `time`). `phashes` (per content, not per file: `blake3`, `profile`, `phash` as 16 hex digits or NULL when the image did not decode, `width`, `height`, `error`; key `(blake3, profile)`), `content_aliases` (`algo`, digest, `size` -> `blake3`, learned when an rclone file listed without BLAKE3 is downloaded for its phash). `ON DELETE CASCADE` from sources to files to hashes and captures. Every upsert of a file replaces its hashes and its capture; `phashes` and `content_aliases` are caches keyed by content and are never pruned with files (deleting the index drops them).
- Why `phashes` per content hash: decoding an image costs far more than hashing its bytes (tens of ms per photo), the same photo often sits in several places and sources, and a rescan must not decode again. Keyed by BLAKE3 (with the profile), a copy, a rescan or another source holding the same bytes reuses the row; a changed file is a new content and is hashed again. Failures are stored too, so a file that does not decode is not retried on every scan.
- Why a `captures` table and not `files.meta`: grouping needs plain columns (the `time` index, exact comparisons) and `meta` already holds the Takeout sidecar of archive members. Why per file and not per content hash: a scan re-reads every file to hash it anyway (no skip of unchanged files yet), and the metadata read is a few KiB from a file hashing just pulled into the page cache, so a per-digest cache would save nothing today. When rescans start skipping unchanged `(size, mtime)` files, their capture rows stay with them.
- Versioning: `PRAGMA application_id` + `user_version`. A mismatch, or a file from the earlier redb-based versions, fails with "Index format changed: ... delete <path> and rescan".
- Writes: one connection per process. A scan writes through `ScanWriter`, which commits in batches and, on `finish()`, deletes the rows under its root that the scan did not see (`seen_scan` pruning). `Bucket::put` writes a single row (tests, small sources).
- Reads: `stats` and `dedupe` open the file with `Mode::ReadOnly` and never create it. `Bucket::duplicate_groups()` is `GROUP BY algo, digest, size HAVING count(*) > 1`, scoped to one bucket, where each file counts only under its preferred algorithm (`PREFERRED_ALGOS`: blake3, sha256, sha1, md5, then others), so a file with three digests is in one group, not three. `DB::cross_source_groups()` groups by `(size, md5)` across buckets and keeps groups spanning at least two sources. `DB::shared_time_captures()` returns the light rows (file id, source, capture, BLAKE3) of every capture whose `time` (to the second) is shared by another file, in any source; `DB::rows_by_id` loads full rows for the groups that survive. `DB::phash_candidates(source, profile)` lists a source's files with their content digest (own BLAKE3, else through `content_aliases`), whether a hash row exists and their preferred other digest; `DB::store_phashes` writes outcomes and aliases in one transaction (existing rows win); `DB::phashed_files(profile)` returns every file of every source whose content has a hash, by source and path. `find_by_hash`, `find_by_size`, `find_duplicates`, `get`, `all` and `count` serve tests and future callers.
- `DB::open_in_memory()` gives tests and benches an index without a file.

### Plans (`src/plan/mod.rs`)

A plan is JSON written with `serde_json::to_vec_pretty` plus a newline:

```
{ "format": "wupdedup-plan", "version": 1, "strategy": "delete",
  "groups": [ { "source", "kind" ("local" | "rclone"; never "archive"), "size", "algo", "digest",
                "keep":    { "path", "size", "mtime_ns"?, "hashes": { algo: hex } },
                "actions": [ { "id", "op" ("delete" | "move" | "archive" | "symlink"), "to"?, "file": { ...as keep } } ] } ],
  "review": [ { "id", "kind", "reason", "files": [ { "source", "file" } ], "evidence"? } ] }
```

- `build_plan(&DB, &DedupeStrategy)` reads the index only, never the disk, so the same index gives a byte-identical file: buckets of kind `local` and `rclone` in name order (buckets of kind `archive` and rows whose key is inside an archive are never planned), `duplicate_groups()` in index order, files by path, the first one kept. Local rows without BLAKE3 or mtime are left out (apply could not verify them). Remote groups get delete actions; other strategies leave them without actions (a remote move can be written into the plan by hand). Move and archive targets are made absolute; targets that collide within the plan get `<stem>.<8 hex of the source path's BLAKE3>.<ext>`.
- Paths (`Key`) are JSON strings when UTF-8, else `{"hex": "..."}`.
- `action_id` = first 32 hex digits of BLAKE3 over the JSON of (source, kind, op, to, the file's evidence, the kept file's evidence): stable, independent of group/action order. `Plan::parse` checks format and version, recomputes every id (an edited action needs no id update), and refuses malformed actions (missing or extra `to`, symlink on a remote, an action on the kept file, the same action twice), groups of any kind other than `local`/`rclone`, and any group whose kept file, duplicate or move target is inside an archive (`archive::is_member_key`: an `:archive:` rclone path or a `<...>.zip!/` key).

Archives in plans (P7 decision, conservative): files inside an archive are never acted on and never serve as the kept copy. Within-archive duplicates (the same photo in an album and a year folder of one Takeout) are reported by `dedupe` only. A local file that also exists in an archive is a cross-source match (`DB::cross_source_groups`, size + MD5), which is report-only like every cross-source match: the local copy gets no action because of the archive copy; it is acted on only when it has a duplicate in its own bucket, exactly as without the archive.
- `plan_id(bytes)` = BLAKE3 of the plan file: an edited plan is a new plan.
- `review` is for humans; nothing in `apply` reads it, and `Plan::parse` does not check it. `build_plan` fills it with the same-moment groups, then the similar-image groups, of every source, archives and remotes included (see Similarity); `build_plan_with(&DB, &DedupeStrategy, &ReviewOptions { phash_threshold })` takes the threshold (main passes `[similarity]`). `id` is optional in hand-written files (adding it kept plan `version` 1: readers ignore the section).

### Media metadata (`src/media/`)

`Capture { kind: Image | Video, time, subsec, offset, make, model, serial }`, read with `nom-exif` 3.8.3 (pure Rust, MIT). Images: `DateTimeOriginal` as the recorded wall clock (`YYYY-MM-DDTHH:MM:SS`), `SubSecTimeOriginal` (digits, trailing zeros removed: `120` = `12`), `OffsetTimeOriginal`, `Make`, `Model` and `BodySerialNumber` (0xA431, read by raw code from the Exif sub-IFD: not in nom-exif's tag enum). Videos (MOV/MP4/3GP): the container creation time as a UTC instant (`...Z`) and the QuickTime make/model; no sub-seconds, no serial. Text fields are trimmed of whitespace and NULs; empty means absent. Times before 1981 (a zeroed QuickTime time reads as 1904, reset clocks as 1970/1980) count as no capture. `read_file(path)` parses with seeks (reads only metadata segments and boxes, also a `moov` at the end); `read_bytes(prefix, name)` parses in-memory bytes (zip members). A file whose metadata cannot be parsed simply has no capture (debug log). One `MediaParser` per thread. `media::fixture` builds tiny JPEGs with a hand-made EXIF segment for tests (checked with exiftool: all tags read back).

### Similarity (`src/similarity/`)

Review-only by design (plan 002 D5): results go to `review[]`, never to actions. Stage 0, same moment (`same_moment_review(&DB)`): files grouped by `MomentKey (media kind, capture time incl. sub-seconds, make, model, serial)`, all compared exactly (an absent field matches only an absent field). Conservative rule, to keep burst frames and other people's shots out:

- an image takes part only with sub-seconds AND at least one camera field (make, model or serial): without sub-seconds, frames of a burst shot within one second would group; without a camera, two cameras' shots of the same instant would;
- a video takes part with at least one camera field (second precision is enough: one camera cannot start two recordings in one second);
- images and videos never group (wall clock vs. UTC instant);
- a group needs at least two different BLAKE3 digests; files without BLAKE3 (rclone entries) are skipped. Exact copies of one member are listed with it, but identical content alone is a duplicate group, not a review item;
- `OffsetTimeOriginal` is not in the key (converters drop it); the offsets seen are listed as evidence.

Each group becomes `{"id", "kind": "same-moment", "reason", "files": [{source, file: path/size/mtime/hashes}], "evidence": {media, capture_time, make?, model?, serial?, utc_offsets?, contents}}`. Items are in key order, files by source and path; `id` is the first 32 hex digits of BLAKE3 over the key, so a moment keeps its id across rescans whatever files join it.

Stage 1, similar images (P13, `similarity::{phash, bktree, group, images}`):

- Hash (`phash.rs`): `image` 0.25.10 with pure-Rust decoders only (JPEG via zune-jpeg, PNG, GIF first frame, WebP, BMP, TIFF; no HEIC/HEIF, AVIF or camera RAW: those need C libraries or a RAW decoder), the EXIF orientation applied (`ImageDecoder::orientation` + `apply_orientation`), then `image_hasher` 4.0.2 (pinned exactly): `HashAlg::Mean` + `preproc_dct()`, 8x8 = 64 bits, Lanczos3 (16x16 grey values, 2-D DCT, the 8x8 lowest frequencies against their mean). Stored as 16 hex digits with the profile string `PROFILE` (algorithm, size, filter, crate versions); change it with any of them, and old rows are simply not used. Only files whose name has an extension in `PHASH_EXTENSIONS` are read; larger than 256 MiB (`MAX_IMAGE_BYTES`) is recorded as failed.
- Image pass (`images::hash_source_images`, run by `scan_source`): candidates are the source's image files whose content has no row of the profile; each content is read once (`Source::open`, up to 256 MiB), its bytes are checked against the listed size and BLAKE3 (a file changed since the listing is left for the next scan), decoded and hashed on the blocking pool, with up to `available_parallelism()` reads in flight, and written in batches of 256. Remote files without BLAKE3 are matched by `content_aliases` first; a download stores the alias. Read errors are logged and counted (`unreadable`), never fatal. `PhashReport { images, computed, failed, reused, unreadable, skipped }` counts per scan; a rescan of an unchanged tree computes 0.
- Search and grouping (`bktree.rs`, `group.rs`): copied from czkawka (MIT, commit 76b4c3e; file headers and `NOTICE`). All distinct hashes go into a BK-tree; each hash, in sorted order, looks up the hashes within the threshold; czkawka's parent assignment links each found hash to the most similar hash that found it, a parent is never re-parented, and hashes shared by several contents always lead a group. A group is a parent and its direct children, so every member is within the threshold of the parent and groups do not chain. Deterministic (sequential, BTreeMap), no `merge_overlapping_groups` (one hash per content, so groups cannot share a file).
- Review (`images::similar_image_review(&DB, threshold)`): nodes are contents (BLAKE3), so byte-identical copies are one content: a group needs two different contents, and exact copies are listed next to them (as in stage 0). Each group becomes `{"id", "kind": "similar-image", "reason", "files", "evidence": {phash (parent), threshold, max_distance, profile, contents: [{blake3, phash, distance, width, height}]}}`, contents by distance; files by source and path; items by their first file. `id` is the first 32 hex digits of BLAKE3 over the kind and the sorted content digests: stable across rescans and plans while the group has the same contents. Threshold: default 8 (`DEFAULT_PHASH_THRESHOLD`, the P10 starting point, `docs/similarity-options-2026.md` §5; the generated fixtures land at 0-1 bits for resized/recompressed copies, 0-3 for 4% crops, 3-6 for 8% crops, unrelated scenes at 11 or more), refused above 16.

### Apply (`src/plan/apply.rs`)

`Applier::new(execute, journal, local_mutator, Remotes).apply(&plan, plan_id, file)`:

1. Actions the journal records as `done` for this plan id are skipped (`already_done`). A group that names a file inside an archive (kept file, duplicate or target) has all its pending actions refused before any source is touched, whatever its kind; a group of kind `archive` is refused as well.
2. Local groups, in order. Gate (also when only reporting, so the preview is honest): the kept file is checked once per group (regular file by `lstat`, size and mtime as planned, re-hash matches BLAKE3); each duplicate must still exist, gets the same full check, the kept file's metadata is re-checked, the two must be different files (`(dev, inode)` on Unix) and their planned digests must agree. Then delete / move / archive go through the local `Mutator` (`LocalFs`; `move_to` never overwrites); symlink (Unix) creates an absolute link next to the duplicate and renames it over it (atomic).
3. Remote groups, per source. `Remotes` refuses every action of a bucket without a `[[rclone]]` table of that name, or whose table lacks `read_write = true`; otherwise it opens the `RcloneSource` once. One `stat_many` looks up every kept file and duplicate of the source with the groups' digest types; each must exist with the planned size and provider digest. Passing deletes run as one `delete_batch`; moves run one by one.
4. Policy: a stale action (changed, missing, or its kept file failed) is refused, reported and journaled as `refused`; the run continues. An action that errors is `failed`; the run continues and the CLI exits non-zero. A journal write error stops the run.
5. With `execute = false` nothing is changed and nothing is written to the journal; counts say what would happen.

The result is a `DedupeResult` (deleted/moved/symlinked/archived/skipped/failed/already done, space freed, refusal and failure messages).

### Journal (`src/journal/mod.rs`)

A separate SQLite file (default `<db_file>.journal.db`, `application_id` 'wupj', `user_version` 1, WAL, `synchronous = FULL`). It is not a cache: deleting or rebuilding the index leaves it intact, and a future schema change must migrate it.

- `plans (id, file, first_seen, last_run)`: every plan file applied.
- `actions (plan_id, action_id, source, op, path, dest, status, detail, attempts, started_at, finished_at)`, primary key `(plan_id, action_id)`. `status` is `pending` (written in one transaction before the action runs), then `done` or `failed`; refusals are `refused`. A retry bumps `attempts`. `path` and `dest` of a done move are what an undo needs.

Re-running `apply` on the same plan file skips `done` actions and retries the rest through the gate (a `pending` row left by a crash is re-checked like any other).

### Dedupe engine (`src/dedupe/mod.rs`)

`DedupeStrategy` (Delete, Move(dir), Symlink, Archive(dir)), the local gate functions apply uses (`verify_unchanged`, `check_pair`, `is_missing`), `replace_with_symlink`, and `DedupeResult`. `DedupeEngine::new(strategy, dry_run).process_duplicates(&[FileInfo])` (or `with_mutator(..)`; default `LocalFs`) turns one group (`files[0]` kept) into a one-group plan and applies it without a journal: the same gate and actions as `apply`.

### Supporting modules

- `content/mod.rs`: `get_type(path)` reads the first 512 bytes and calls `type_of(head, name)`, which asks `infer` and falls back to a small extension table, then `application/octet-stream` (archive members use `type_of` on the bytes seen while hashing).
- `logging.rs`: `parse_level` + `init`, a `tracing_subscriber` fmt layer with an `EnvFilter` (`RUST_LOG` wins over the configured level).
- `profiler/mod.rs`: when enabled, logs the total duration of a scan.

## Data flow

Scan:

```
main.rs: Config::load + CLI overrides
  -> load_sources -> DB::init(db_file) -> scan_source(source, db) per source:
       source_bucket(name, kind) -> overlap check -> begin_scan(root)
       -> source.list() stream:
            local: walkdir thread (regular files) -> rayon: BLAKE3+MD5+SHA-1 + MIME (+ capture for photos/videos) per file -> channel
            archive (local zip): thread: central directory + sidecar JSON -> rayon (one zip reader per task):
                                 stream member -> BLAKE3+MD5+SHA-1 (+ stored CRC-32) + MIME + sidecar meta (+ capture from the first 256 KiB) -> channel
            rclone (incl. :archive:): tokio task reading `rclone lsjson` lines -> channel
       -> ScanWriter batched puts -> finish (prune unseen) | on Err item: abort (keep rows, no prune)
       -> if source.phash_images(): image pass: phash_candidates -> open + read (once per new content)
            -> decode + orient + pHash (blocking pool) -> store_phashes (+ content_aliases for downloads)
```

Plan / apply / dedupe:

```
plan:   DB::open(ReadOnly) -> build_plan_with(db, strategy, [similarity]) (+ same_moment_review, similar_image_review -> review[]) -> Plan::to_bytes -> --out FILE | stdout
apply:  read PLAN -> plan_id = BLAKE3(bytes) -> Plan::parse (recompute ids)
          -> Journal::open (--yes) | open_read_only -> Applier::apply:
               skip done -> local groups: gate -> journal pending -> LocalFs / symlink -> journal done|failed
                         -> remote groups per source: Remotes (read_write?) -> stat_many gate
                              -> journal pending -> delete_batch / move_to -> journal done|failed
          -> report; non-zero exit on failed actions
dedupe: DB::open(ReadOnly) -> report groups + cross-source groups (size + MD5, report only)
          -> with --strategy: build_plan -> apply (execute only with --yes and without --dry-run)
```

## Concurrency

The CLI runs on a tokio runtime. `LocalSource::list` walks on a plain thread and hashes on the rayon pool, sending entries over a bounded tokio channel; the async scan loop consumes the stream and one connection writes. `ArchiveSource::list` works like it: a plain thread reads the zip's directory and sidecars, rayon tasks (each with its own zip reader) hash members. `RcloneSource::list` reads rclone's stdout on a tokio task (the child is killed when the stream is dropped). The image pass runs in the scan task: reads overlap through `buffer_unordered`, decoding runs on tokio's blocking pool, and one transaction per batch writes the results. `Mutator` is synchronous, and so is `apply` (rclone mutations and lookups run `std::process` children). The SmugMug client is async (`reqwest`). The `DB` handle is shared behind a mutex; buckets from separate threads can write concurrently (serialized by the connection).

## Roadmap

Not implemented; see `docs/direction-decision-2026.md` and `docs/review-2026.md` §7 for detail.

- SmugMug through rclone (PR #9963).
- Archives: tar and other formats; Takeout sidecar metadata for zips in a cloud (one bulk copy of the sidecars instead of a download each); MD5 for cloud zip members (download).
- An `undo` command over the journal's done moves; exporters of plans to other tools.
- Scan pipeline: stream entries into hashing, skip unchanged `(size, mtime)` on rescan.
- Similarity: threshold tuned on an evaluation set (P14); HEIC/AVIF/RAW decoding (C libraries or a RAW decoder, needs a decision); rotation/flip-invariant hashing (czkawka's 8 orientations); perceptual hashes for `:archive:` cloud zips; videos; pruning of `phashes`/`content_aliases` rows no file references. More stage-0 signals: Live Photo content identifiers, burst UUIDs, RAW+JPEG and HEIC+JPEG name pairs, Takeout `-edited` copies (`docs/similarity-options-2026.md`); capture metadata for rclone files (needs a download, through `open`).
