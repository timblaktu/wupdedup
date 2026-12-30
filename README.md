# wupdedup

A command-line tool that indexes files and finds and removes exact duplicates. Written in Rust.

Status: early. Local filesystem scanning and deduplication work, and every action is guarded by a safety check against the disk. Remotes reachable through rclone can be scanned, and duplicates on them deleted when you mark the remote read-write. Google Takeout and exporter zips (local, or in a cloud through rclone) can be scanned read-only. SmugMug is scanned as an rclone remote, using an rclone build that wupdedup's Nix package patches with SmugMug support (rclone PR #9963 plus a read-only `permissions` option); see [docs/DRY-RUN.md](docs/DRY-RUN.md).

## What it does

- `scan` walks a directory tree, hashes every regular file with BLAKE3, MD5 and SHA-1 in one read (files in parallel) and records path, size, mtime, MIME type and the digests in a SQLite index file.
- `scan` also reads zip archives (`[[archive]]`, below) without extracting them, and attaches Google Takeout's JSON sidecar metadata to the photos it describes.
- For photos and videos (by extension: JPEG, HEIC, AVIF, TIFF/RAW, PNG, WebP, MOV, MP4, 3GP, ...), `scan` also records the capture time and camera from the EXIF or QuickTime metadata (local files and local zip members; not for rclone remotes, where it would cost a download per file).
- For images in formats with a pure-Rust decoder (JPEG, PNG, GIF, WebP, BMP, TIFF; not HEIC, AVIF or camera RAW), `scan` also computes a 64-bit perceptual hash after turning the image upright by its EXIF orientation. Hashes are stored per content (BLAKE3), so identical copies are decoded once and rescans decode only new or changed images. Local files and local zip members are hashed; rclone remotes only with `phash = true` (one download per new image).
- `dedupe` reports groups of files with the same size and hash within one source, and can delete, move, archive or symlink the extra copies. It also reports files found in several sources with the same size and MD5 (report only).
- `plan` writes the actions for every duplicate to a reviewable JSON file; `apply` re-checks and executes them, recording each in a journal. The plan also lists, for review only, files that look like versions of one shot: same capture moment and camera, different content (a re-encoded or resized copy that kept its EXIF), and images that look alike by their perceptual hash (resized, recompressed, lightly cropped copies).
- `stats` prints how many files each source has in the index.

Symlinks, sockets, FIFOs and device files are not indexed. Scan roots are canonicalized, so the same tree reached through a relative path, an absolute path or a symlink gets the same keys. A root that overlaps a root already indexed in the same source is refused. Rescanning a root removes index entries for files that are gone.

Linux and macOS are supported. Windows is untested; the `symlink` strategy is Unix only.

## Installation

```bash
git clone https://github.com/timblaktu/wupdedup
cd wupdedup

# With Nix (provides the pinned toolchain)
nix build              # binary in ./result/bin/wupdedup

# Or with a Rust toolchain (edition 2024)
cargo build --release  # binary in target/release/wupdedup
```

SQLite is bundled and statically linked; no system libraries are needed.

## Usage

```bash
# Index a directory (default index file: ./wupdedup.db)
wupdedup scan --local /path/to/photos

# Use another index file, more logging
wupdedup --db-file photos.db --log-level debug scan --local /path/to/photos

# Indexed file counts
wupdedup stats
```

### Deduplication

```bash
# List duplicate groups
wupdedup dedupe --show-only

# Report what a strategy would do (nothing changes without --yes)
wupdedup dedupe --strategy delete

# Preview with the full safety check, without changing anything
wupdedup dedupe --strategy delete --dry-run

# Apply
wupdedup dedupe --strategy delete --yes
wupdedup dedupe --strategy move --target-dir /path/to/duplicates --yes
wupdedup dedupe --strategy archive --target-dir /path/to/archive --yes   # keeps the directory structure
wupdedup dedupe --strategy symlink --yes                                  # Unix only
```

In each group the file whose path sorts first is kept. There is no interactive prompt: `--yes` applies the strategy to every group. `dedupe` exits non-zero if any action fails.

Before acting on a duplicate (and in `--dry-run`), wupdedup checks against the disk that the kept file and the duplicate are still regular files with the size and mtime recorded by the scan, that they are two different files (not the same inode), and re-hashes them to confirm the content still matches. Files that fail the check are skipped and listed under "Refused by safety check". Rescan after changing files.

### Plan, review, apply

```bash
# Write the plan (default strategy: delete; default output: stdout)
wupdedup plan --out plan.json
wupdedup plan --strategy move --target-dir /path/to/duplicates --out plan.json

# Report what applying it would do (runs the safety check, changes nothing)
wupdedup apply plan.json

# Execute it
wupdedup apply plan.json --yes
```

The plan lists, per group of identical files, the evidence (size and digest), the file to keep and one action per other copy, with the size, digests and mtime the index recorded. Edit it before applying: delete an action to keep that copy, or swap a group's `keep` with an action's `file` to keep another copy. The same index always gives the same plan, byte for byte. A `review` section lists findings for a human; `apply` never acts on it.

Review items of kind `same-moment` list files captured at the same moment by the same camera whose content differs, with the evidence (capture time, make, model, serial, each file's source, path, size and digests) and an id that stays the same across rescans. The rule is deliberately strict, to keep burst shots out: photos must record sub-seconds and a camera (make, model or serial), videos a camera; every field must match exactly. Copies with identical content are ordinary duplicate groups.

Review items of kind `similar-image` list images whose perceptual hashes differ in at most `similarity.phash_threshold` of 64 bits (default 8), with each content's hash, its distance to the group's first hash and its size in pixels. Exact copies are listed with their group but count as one content. A perceptual hash survives resizing, recompression and small crops, but not larger crops, rotations without an EXIF tag, or heavy edits; and two different photos of a similar scene can match, so check every group by eye. The id stays the same across rescans while the group holds the same contents.

Decide by hand what to keep; to act on a review item, write it into `groups` as an action.

`apply` checks every action against the files right before running it, like `dedupe`: anything changed, missing, or whose kept copy changed is refused and listed; the other actions still run. It exits non-zero if an action fails. Every action is recorded in a journal, a separate SQLite file (`<db_file>.journal.db` by default; `journal_file` / `--journal-file` to move it) that survives deleting the index. Running `apply` again on the same plan file skips what is already done; moves are recorded with their source and target. `dedupe --strategy ... --yes` is a shortcut for plan + apply and is journaled too.

`stats`, `dedupe` and `plan` open the index read-only and fail if it does not exist. An index written by an older wupdedup version (an older schema, or the redb index before SQLite) is rejected with a message to delete it and rescan.

## Configuration

Settings are read from, highest precedence first:

1. Command-line options (`--db-file`, `--log-level`, `--profile`), only when given
2. Environment variables `WUPDEDUP_*`, including those set in a `.env` file in the current directory
3. `config.local.toml`, then `config.toml`, in the current directory (both optional; YAML and JSON also work)
4. Built-in defaults

| Key | Environment variable | Default |
|---|---|---|
| `log_level` | `WUPDEDUP_LOG_LEVEL` | `info` |
| `db_file` | `WUPDEDUP_DB_FILE` | `wupdedup.db` |
| `journal_file` | `WUPDEDUP_JOURNAL_FILE` | `<db_file>.journal.db` |
| `profile.enabled` | `WUPDEDUP_PROFILE__ENABLED` | `false` |
| `local.root_path` | `WUPDEDUP_LOCAL__ROOT_PATH` | none |
| `similarity.phash_threshold` | `WUPDEDUP_SIMILARITY__PHASH_THRESHOLD` | `8` (bits of 64; at most 16; 0 lists only equal hashes) |

Nested keys use a double underscore after the section name. `RUST_LOG`, when set, overrides the log level. `--profile` logs the total run time.

Example `config.toml`:

```toml
log_level = "info"
db_file = "wupdedup.db"

[local]
root_path = "/path/to/photos"
```

Remotes are scanned through [rclone](https://rclone.org), which holds all cloud credentials in its own config; wupdedup stores none. One `[[rclone]]` table per remote:

```toml
[[rclone]]
name = "gdrive"              # bucket name in the index
remote = "gdrive:Photos"     # any rclone path: remote:, remote:dir, :local:/dir
hash_types = ["md5"]         # optional; default: the first of md5, sha1, sha256 the backend lists
config_file = "/path/rclone.conf"  # optional; default: rclone's own config
read_write = false           # optional; true lets apply delete and move files on this remote
phash = false                # optional; true downloads each new image once for its perceptual hash
exclude = []                 # optional; rclone --exclude patterns for this remote's listing only
extra_args = []              # optional; more rclone flags for every call on this remote
```

Listing uses the provider's stored hashes (`rclone lsjson --hash`) and never downloads; files on backends without hashes are counted as needing a download. Remotes are read-only unless `read_write = true`: `apply` refuses actions on any other remote. Plans delete remote duplicates only (other strategies apply to local files; a remote move can be written into the plan by hand). Before acting, `apply` looks the files up again on the remote and refuses any whose size or provider digest changed; the deletes then run in one rclone process. rclone >= 1.72 must be on PATH (the Nix package and dev shell provide it), or set `WUPDEDUP_RCLONE` to the binary.

rclone options are per remote. `exclude` (`["/Personal Vault/**"]`) goes only to that remote's listing; a directory pattern (`**` or a trailing `/`) turns off rclone's fast ListR listing for that remote, which on Google Drive is about 7x slower, so keep Drive free of excludes. `extra_args` (`["--drive-skip-shortcuts", "--checkers", "16"]`) go to every rclone call on that remote; filter and log flags are refused there. Global `RCLONE_EXCLUDE`, `RCLONE_MAX_AGE` and the other `RCLONE_*` filter and log variables are refused, because they would reach every remote and `rclone delete`.

A scan prunes index rows only after a complete listing. rclone can exit 0 with a short listing (rclone issue #10791), so a listing that logged an ERROR counts as incomplete, and a complete listing of an rclone remote that would remove more than 10% of its rows (and at least 100) keeps them and stops with a message. After `apply` deleted files, or after adding an `exclude`, rescan with `wupdedup scan --accept-removals`.

Zip archives (Google Takeout parts, exporter zips) are scanned read-only, one `[[archive]]` table per zip:

```toml
[[archive]]
name = "takeout"             # bucket name; the parts of one Takeout may share it
path = "/data/takeout-20240115T101010Z-001.zip"   # a local zip, or instead:
# remote = "gdrive:Takeout/takeout-20240115T101010Z-001.zip"  # a zip in a cloud, through rclone
provenance = "takeout"       # optional: takeout (default), takeout:<date>, exporter:<tool>
# hash_types, config_file: as for [[rclone]], remote zips only
```

Local zips are read in place: each member is hashed (BLAKE3, MD5, SHA-1, plus the CRC-32 stored in the zip) by streaming it out of the zip, and keyed `<zip path>!/<member path>`. A `takeout` provenance gets its date from the zip's name (`takeout-20240115T...` gives `takeout:2024-01-15`), else from the zip's modification time. Takeout's JSON sidecars (`IMG_1.jpg.json`, `IMG_1.jpg.supplemental-metadata.json`, also truncated or with `(1)` counters) are not indexed; their content (capture time, place, description) is stored with the photo they describe. A zip in a cloud is listed through rclone's archive backend (`:archive:<remote path>`); it offers CRC-32 only, so its members are not matched against other sources by MD5 yet, and sidecars there are skipped by name without reading their metadata.

Nothing inside an archive is ever deleted, moved or used as the kept copy: plans contain no actions on archive files, and `apply` refuses any that are written in by hand. A local file that also exists in an archive is reported as the same file in two sources (with the archive's provenance) and is not acted on because of it; duplicates inside one archive are reported only.

`wupdedup scan` without `--local`, or `wupdedup` with no command, scans every configured source. SmugMug is an `[[rclone]]` remote (`name = "smugmug"`, `remote = "smugmug:"`); the old `[smugmug]` section and `WUPDEDUP_SMUGMUG__*` variables are refused with a pointer to it.

## Limitations

- Exact duplicates only (same size and hash: BLAKE3 for local files and local zip members, the provider's digest for remotes). Similar photos are only listed for review (same EXIF moment, or a perceptual hash within the threshold), never acted on. HEIC, AVIF and RAW files get no perceptual hash. Actions apply within one local or rclone source; matches across sources, and anything inside an archive, are reported, never acted on.
- Archives: zip only (no tar); zip members compressed with bzip2, zstd, xz, LZMA or PPMd, or encrypted, are skipped with an error (keeps the build pure Rust).
- The scan collects the directory listing in memory before hashing, and re-hashes every file on each rescan.
- A group whose kept file changed or vanished is refused as a whole: rescan and plan again.
- The journal records enough to undo moves, but there is no `undo` command yet.

## Roadmap

Planned, not implemented:

- Drop the rclone patch once SmugMug support (rclone PR #9963) and the `permissions` option are released upstream.
- Tar archives; Takeout sidecar metadata and MD5 for zips in a cloud.
- An `undo` command over the journal.
- A threshold for similar images measured on real photos, perceptual hashes for HEIC/AVIF/RAW and for zips in a cloud, and rotation-invariant matching.

Design notes live in `docs/` (for example `docs/direction-decision-2026.md` and `docs/review-2026.md`).

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): modules, index schema, data flow
- [docs/TESTING.md](docs/TESTING.md): test suites and how to run them
- [CONTRIBUTING.md](CONTRIBUTING.md): development environment, policies, common tasks

## License

MIT, see [LICENSE](LICENSE).

## Acknowledgments

Started as a Rust rewrite of a Go tool based on [smugmug-backup](https://github.com/tommyblue/smugmug-backup).
