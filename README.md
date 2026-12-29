# wupdedup

A command-line tool that indexes files and finds and removes exact duplicates. Written in Rust.

Status: early. Local filesystem scanning and deduplication work, and every action is guarded by a safety check against the disk. Cloud sources are not usable yet (see [Roadmap](#roadmap)).

## What it does

- `scan` walks a directory tree, hashes every regular file with BLAKE3, MD5 and SHA-1 in one read (files in parallel) and records path, size, mtime, MIME type and the digests in a SQLite index file.
- `dedupe` reports groups of files with the same size and hash within one source, and can delete, move, archive or symlink the extra copies (local sources only). It also reports files found in several sources with the same size and MD5 (report only).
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

`stats` and `dedupe` open the index read-only and fail if it does not exist. An index written by an older wupdedup version (before the SQLite index) is rejected with a message to delete it and rescan.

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
| `profile.enabled` | `WUPDEDUP_PROFILE__ENABLED` | `false` |
| `local.root_path` | `WUPDEDUP_LOCAL__ROOT_PATH` | none |
| `smugmug.api_key` etc. | `WUPDEDUP_SMUGMUG__API_KEY` etc. | none |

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
```

Listing uses the provider's stored hashes (`rclone lsjson --hash`) and never downloads; files on backends without hashes are counted as needing a download. Remote sources are read-only. rclone >= 1.72 must be on PATH (the Nix package and dev shell provide it), or set `WUPDEDUP_RCLONE` to the binary.

`wupdedup scan` without `--local`, or `wupdedup` with no command, scans every configured source. A `[smugmug]` section is accepted (see `config.smugmug.example.toml`), but only `mock_mode = true` works today: the real client has no OAuth signing yet and fails with an error.

## Limitations

- Exact duplicates only (same size and hash: BLAKE3 for local files). Actions apply within one local source; matches across sources are reported, never acted on.
- The scan collects the directory listing in memory before hashing, and re-hashes every file on each rescan.
- No undo journal for applied actions.

## Roadmap

Planned, not implemented:

- SmugMug through rclone, changes to remote sources, and archives (zip/tar) as sources.
- A plan/apply workflow: write the intended actions to a reviewable plan, then apply it.
- Near-duplicate detection for photos (perceptual hashing). The unused `image`/`image_hasher` dependencies were removed until this is designed.

Design notes live in `docs/` (for example `docs/direction-decision-2026.md` and `docs/review-2026.md`).

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): modules, index schema, data flow
- [docs/TESTING.md](docs/TESTING.md): test suites and how to run them
- [CONTRIBUTING.md](CONTRIBUTING.md): development environment, policies, common tasks

## License

MIT, see [LICENSE](LICENSE).

## Acknowledgments

Started as a Rust rewrite of a Go tool based on [smugmug-backup](https://github.com/tommyblue/smugmug-backup).
