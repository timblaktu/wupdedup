# Ecosystem re-survey (2026-12-29)

The last prior-art survey for wupdedup is the Go-era README on `main` (January 2023). The project was then idle from 2025-09-30. This document re-surveys six areas for what is new or changed, and gives each candidate an ADOPT / WATCH / IGNORE verdict. Each area was researched by a separate agent on 2026-12-28/29; the area reports follow the synthesis unchanged except where noted.

## Executive synthesis

Two facts reshape the problem since 2023:

1. **Google Photos closed its library API on 2025-03-31.** Third-party apps can only see what they created. Google Takeout is now the only way out, so Takeout ingestion becomes a first-class source.
2. **rclone exposes server-side hashes for almost every cloud.** `rclone lsjson -R --hash` lists GDrive, OneDrive, Dropbox, Box, pCloud, B2, S3 and more with provider hashes and no downloads. Writing per-cloud clients is no longer worth it. SmugMug is the exception: rclone has no SmugMug backend, which keeps wupdedup's own SmugMug connector valuable.

| Area | Headline verdict |
|---|---|
| 1. Rust dedup tools | Keep the index, cross-source size grouping and keep-which-copy planner custom (no tool indexes remote files). ADOPT `reflink-copy` for a copy-on-write clone action; WATCH fclones (best pipeline and safety checks, copy its design, do not depend on it: no merges since 2025-03, `sled` cache) and czkawka_core (active but heavy, API breaks every major); rmlint JSON import at most. Found a data-loss bug: the symlink action deletes before linking |
| 2. Storage abstraction | ADOPT an `RcloneStrategy` (`lsjson --hash`); WATCH OpenDAL (no SmugMug backend, drive services lack checksums); remove the unused `object_store` |
| 3. Photo platforms | SmugMug stays the one live API connector (ArchivedMD5 + ArchivedSize, crate 0.11); Google Photos via Takeout only; iCloud via icloudpd/osxphotos output folders; Immich as a downstream UI/target |
| 4. Similarity | ADOPT pHash/dHash with `image_hasher` 4 plus `libheif-rs` for HEIC, near-dups reported for review only; embeddings (CLIP/DINOv2 via ort or candle) later, opt-in |
| 5. Storage/indexing | ADOPT SQLite (rusqlite) instead of redb, with the DB as a rebuildable cache; size -> xxh3 partial -> BLAKE3 pipeline; DuckDB optional for analytics; content-defined chunking (CDC) mostly not worth it for media |
| 6. Adjacent projects | No open project does a global cross-provider content index with reproducible canonical-copy decisions. Spacedrive v2 is the closest overlap (WATCH). Pivot idea: wupdedup as **index + reviewable migration planner** that emits rclone / git-annex / Immich plans, run after a restic snapshot |

**Correction to area 5:** the area 5 report says perceptual hashing is "already covered" by `image_hasher`. It is not: `image_hasher` is declared in `Cargo.toml` but never used (see `docs/upgrade-audit-2026.md`). Perceptual hashing has to be built.

**What this means for the roadmap (input to plan 001 T6):** keep the `StorageStrategy` trait and the SmugMug connector; add rclone and Takeout as sources instead of more per-cloud clients; decide redb 5 vs SQLite before investing in the index schema; add perceptual hashing as a review-only stage; consider turning the `dedupe` actions into a plan emitter rather than an executor.


---

## T5 Area 1: Rust dedup tools and libraries - reuse or embed instead of re-implementing? (state as of 2026-12-29)

Data sources: crates.io API, GitHub API, Codeberg API, raw source files fetched from upstream `master`/`main` on 2026-12-29. No local clones were needed; nothing was built.

### Summary verdict table

| Project | Lang / license | Latest (date) | Library? | Verdict | One-line reason |
|---|---|---|---|---|---|
| fclones | Rust / MIT | 0.35.0 (2025-03-03) | Yes, real `pub` API (`group_files`, `dedupe`, `DedupeOp`) | WATCH (borrow design, do not depend) | Best-in-class local pipeline and safest link/remove code, but upstream stalled since 2025-03, 8+ unmerged fix PRs from Dec 2026, cache on abandoned `sled` |
| czkawka_core | Rust / MIT | 12.0.2 (2026-09-09) | Yes, but app-shaped (i18n, progress, GUI params) | WATCH (mine for code, do not depend) | Most active project in the space (commits daily), but huge dep tree, MSRV 1.99, breaking cache/API every major |
| krokiet / czkawka_gui | Rust / GPL-3.0-only | 12.0.2 (2026-09-09) | No (GUI apps) | IGNORE | GPL apps; czkawka GTK deprecated in 12.0 in favor of Slint-based Krokiet |
| image_hasher (czkawka org) | Rust / MIT OR Apache-2.0 | 4.0.2 (2026-12-22) | Yes | ADOPT (upgrade 2.0 -> 4.x) | wupdedup already depends on 2.0; czkawka 12 uses 4.0.2 with geometric invariance support |
| similario_core / vid_dup_finder_lib | Rust / MIT; MIT OR Apache-2.0 | 0.2.1 (2026-07-06); 0.4.0 (2025-04-18, repo archived) | Yes | WATCH (see Area 4) | Video similarity; similario_core is czkawka's new video engine, vid_dup_finder_lib is archived |
| reflink-copy | Rust / MIT OR Apache-2.0 | 0.1.35 (2026-12-25) | Yes, small focused API | ADOPT | De-facto standard CoW clone crate (23M downloads), Linux FICLONE + macOS clonefile + Windows ReFS, maintained by cargo-bins |
| reflink (nicokoch) | Rust / MIT/Apache-2.0 | 0.1.3 (2019-04-02) | Yes | IGNORE | Unmaintained since 2019; reflink-copy is its maintained fork |
| dupe-krill | Rust / MIT | 1.5.0 (2025-10-09) | Yes (`Scanner`, `reflink_or_hardlink`) | IGNORE (read once) | Hardlink-centric local tool, tiny API, ~1 release/year; nice lazy block-compare idea |
| ddh | Rust / LGPL-3.0 | 0.13.0 (2022-11-13) | Yes (`deduplicate_dirs`) | IGNORE | No release in 4 years, LGPL, naive pipeline |
| yadf | Rust / MIT | 1.5.2 (2026-10-16) | Author says "binary crate, I wouldn't recommend it" as a lib | IGNORE | Active again in Oct 2026 but explicitly not a library |
| deduplicator (sreedevk) | Rust / MIT | 0.3.1 (2025-07-19) | No (TUI app) | IGNORE | App only, nothing reusable beyond fclones ideas |
| dup-indexer | Rust / MIT OR Apache-2.0 | 0.5.2 (2026-11-17, archived) | Yes | IGNORE | Name collision only: in-memory value interning, not file dedup |
| `czkawka` crate 0.0.1 | ? / MIT | 0.0.1 (2026-12-13) | No | IGNORE (do not depend) | Not the real project: a placeholder published by a third party (repository field points to a security vendor). The real crates are `czkawka_core`/`czkawka_cli` |
| rmlint | C / GPL-3.0 | v2.11.0 (2026-11-01) | No (CLI, JSON output) | WATCH (interop only) | Revived: first minor release since 2.10.2; xattr checksum cache, `--dedupe`, `--is-reflink`, JSON replay; GPL C so no embedding |
| jdupes | C / MIT | v1.31.3 (2026-10-20, Codeberg) | No (CLI; libjodycode is a C helper lib) | IGNORE (benchmark reference) | Moved to Codeberg in 2023, GitHub is a stub; solid reference for hash DB and `-B` dedupe semantics |
| fdupes | C / MIT-style | v2.5.2 (2026-12-11) | No | IGNORE (benchmark reference) | Still maintained, has an SQLite hash cache since 2.2 |
| dduper | Rust (was Python) / GPL-2.0 | 0.0.5 in Cargo.toml, not on crates.io; commits to 2026-12 | No (binary) | IGNORE (unless btrfs-only mode) | Rewritten in Rust in 2026; uses btrfs csum tree (no re-reading) + SQLite cache; btrfs-only, GPL |
| bees | C++ / GPL-3.0 | v0.11 (2025-06-22) | No (daemon) | IGNORE (document as complement) | btrfs block-level background dedup daemon; orthogonal to file-level cross-cloud dedup |
| duperemove | C / GPL-2.0 | v0.15.2 (2025-05-14) | No (CLI) | IGNORE (document as complement) | Extent-level FIDEDUPERANGE dedup for btrfs/XFS with SQLite hashfile; can consume a file list |

Bottom line: no Rust crate exists that wupdedup can embed as "the dedup engine" without inheriting a CLI/GUI app's assumptions. ADOPT two small, focused crates (`reflink-copy`, `image_hasher` 4.x); copy (with attribution, all MIT) the staged hashing pipeline and the link/remove safety protocol from fclones and czkawka_core; keep the index, the cross-backend model and the planner custom.

### What wupdedup does today (relevant gaps)

Observed in `src/storage/local.rs` and `src/dedupe/mod.rs`:

- Every local file is fully Blake3-hashed during `scan_tree` (64 KiB reads), with no size grouping first, no partial hash stage, and no reuse of a previous scan's hash when (size, mtime, inode) are unchanged. That is the single biggest performance gap versus every tool below.
- `DedupeStrategy` = Delete / Move / Symlink / Archive. No hardlink, no reflink.
- Symlink action does `remove_file(duplicate)` then `symlink(original, duplicate)`: if the symlink call fails, the duplicate is gone and nothing replaces it. fclones and czkawka both rename the target to a temp name first and roll back on failure.
- No re-verification at action time (file could have changed since the scan; the index could be stale). fclones re-checks length and mtime and can bail out if a file was modified after a timestamp.
- `walkdir = 2.5` (walkdir 3.1.1 shipped 2026-12-12); `image_hasher = 2.0` (4.0.2 current).

### Per-project detail

#### fclones (pkolaczk/fclones)

- Links: https://github.com/pkolaczk/fclones , https://crates.io/crates/fclones , https://docs.rs/fclones
- Version: 0.35.0, 2025-03-03 (crates.io and GitHub release). fclones-gui 0.2.0 dates from 2023-06-27.
- Maintenance: 3,055 stars, 121 open issues. Last commit on master is the 0.35.0 bump (2025-03-03); the commits before that were dependency/vuln bumps. In Dec 2026 two outside contributors opened 11 fix PRs (#369-#379: severe slowdown hashing large files sequentially, panic with `--rf-over` on dedupe, autofs mounts triggered on startup, ENAMETOOLONG temp names during dedupe, prefix/suffix offset underflow). None merged so far. Classic "finished but bus-factor-1" project.
- License: MIT.
- Library surface (`lib.rs`): `pub mod config, log, progress, report`; re-exports `GroupConfig`, `DedupeConfig`, `Priority`, `group_files`, `write_report`, `FileGroup`, `FileSubGroup`, `dedupe`, `DedupeOp {Remove, Move, SymbolicLink, HardLink, RefLink}`, `log_script`, `run_script`, `sort_by_priority`, `PartitionedFileGroup`, `FileHash`, `FileId`, `FileInfo`, `FileLen`, `DiskDevices`. It is usable as a library, but `GroupConfig` is the clap CLI struct (clap is a non-optional dependency), the walker is internal, inputs are local paths only, and there is no hook to inject remote entries or an external index.
- Pipeline (phases in `group.rs`): Walk -> GroupBySize -> FetchExtents (FIEMAP physical ordering for spinning disks) -> GroupByPrefix -> GroupBySuffix -> GroupByContents. Prefix/suffix are small reads (4 KiB class, block-aligned) so most non-duplicates are eliminated with 1-2 I/Os. Hash function selectable: metrohash128 (default, non-crypto), xxh3, blake3, sha2, sha3 (features). Hardlinks are collapsed by `FileId` (dev, inode) so they are not double-counted. Per-device thread pools with SSD/HDD detection. `--isolate` path-prefix subgroups (only report a group if it spans roots) is conceptually close to wupdedup's cross-source matching.
- Caching: optional `--cache`, a `typed-sled` tree keyed by (FileId, chunk length) storing (mtime ms, file len, data len, hash). sled 0.34.7 is effectively abandoned (last release 2024-10, 1.0 never shipped), which is another reason not to take the dependency.
- Action safety (`dedupe.rs`, `reflink.rs`): split into `fclones group` (report) and `fclones link/dedupe/remove/move` (consume report), which is the right UX for wupdedup too. Before acting: re-stat every file and refuse if the length changed or mtime moved; `--modified-before` cutoff; optional file locks; priority rules decide the keeper; hardlink/reflink groups are partitioned by device id so cross-device links are never attempted; link ops rename the victim to a temp file, create the link, then delete the temp (roll back on failure); reflink on Linux uses FICLONE and restores owner, permissions, timestamps and xattrs; `--dry-run` emits a shell script instead.
- Verdict for wupdedup: WATCH. Copy the phase design, the (FileId, len, mtime) cache key, and the dedupe safety protocol. Do not depend: stalled upstream, clap/sled coupling, local-paths-only model.

#### czkawka / czkawka_core / krokiet (qarmin/czkawka)

- Links: https://github.com/qarmin/czkawka , https://crates.io/crates/czkawka_core , https://crates.io/crates/krokiet
- Version: 12.0.2, 2026-09-09 (12.0.0 on 2026-06-28; 11.0.1 on 2026-02-21). Commits land almost daily (last 2026-12-28, Krokiet moved to a "Zelazo" framework); several recent commits are tagged `[AI]`.
- Maintenance: 36,817 stars, ~300 open issues. Very active, single primary maintainer.
- License: `czkawka_core` and `czkawka_cli` MIT; `krokiet` GPL-3.0-only (repo root splits licenses: MIT outside the app crates, CC-BY-4 icons).
- 12.0 changes relevant here: Czkawka GTK deprecated (12.0 is its last release; Krokiet is the GUI). Prehash now hashes head AND tail. Similar images gained geometric invariance (rotations/flips). Similar videos switched to a new engine (`similario_core`) and can match by audio. Broken-files mode now runs multiple checkers (ffprobe fast / ffmpeg full decode, fonts, JSON/XML/TOML/YAML/SVG, archives). All caches were invalidated by 12.0 (prehash, images, videos, broken files).
- Library surface: tools under `czkawka_core::tools::{duplicate, similar_images, similar_videos, same_music, broken_files, empty_files, big_file, bad_extensions, bad_names, invalid_symlinks, exif_remover, video_optimizer, ...}`, each a struct driven by a parameter struct plus `CommonToolData`, reporting via progress channels and a stop flag. It is a library in the sense that the GUI and CLI share it, but it is shaped for those frontends (localization, logging, cache-folder conventions).
- Dependency weight: rust-version 1.99, edition 2024; pulls rayon, crossbeam, i18n-embed + fluent, symphonia (all codecs), rusty-chromaprint, lofty, zip/7z/tar/zstd/bzip2/lzma, lopdf, imagia (its own pure-Rust image stack), image_hasher, similario_core, trash, bincode 1. Embedding it would roughly double wupdedup's build.
- Duplicate pipeline (`tools/duplicate`): check modes Name, SizeName, Size, Hash. Hash mode: group by size -> optional hide hardlinks -> prehash (4 KiB head + 4 KiB tail) -> full hash. Hash types Blake3, CRC32, XXH3. Reference folders (files there are never deleted, only matched against) are a direct analogue of "this cloud is the source of truth".
- Caching (`common/cache.rs`): per-tool cache files in the user cache dir, bincode (optional JSON mirror), keyed by path, validated on load by size AND mtime; separate prehash and full-hash caches with minimum-size thresholds. Simple and effective; a whole-file rewrite each run.
- Action safety: `DeleteMethod` variants (all except newest/oldest, one newest/oldest, hardlink, none) with `dry_run`; delete can go to the OS trash (`trash` crate); `make_hard_link` renames dst to a random `*.czkawka_tmp`, hard-links, removes temp, and on failure moves the original back with an explicit "rollback failed, your file is at X" error. No reflink action.
- Verdict: WATCH (core); IGNORE (krokiet, GPL app). Reuse its building blocks instead: `image_hasher` (ADOPT 4.x), possibly `similario_core` (Area 4), and copy the reference-folder concept and the hardlink rollback logic.

#### image_hasher, similario_core, vid_dup_finder_lib (similarity building blocks)

- image_hasher 4.0.2 (2026-12-22, https://github.com/qarmin/img_hash, MIT OR Apache-2.0): the maintained fork of `img_hash`. wupdedup pins 2.0; czkawka uses 4.0.2 with `default-features = false, features = ["unstable_imagia"]`. ADOPT (upgrade). Area 4 covers algorithm choice.
- similario_core 0.2.1 (2026-07-06, MIT): czkawka's new video-similarity engine (needs ffmpeg at runtime). WATCH.
- vid_dup_finder_lib 0.4.0 (2025-04-18): repo archived. IGNORE for new work.

#### reflink-copy (cargo-bins/reflink-copy)

- Links: https://github.com/cargo-bins/reflink-copy , https://crates.io/crates/reflink-copy
- Version: 0.1.35, 2026-12-25. 23.0M total downloads, 5.9M recent (it sits under cargo-binstall and other tooling). Commits weekly.
- License: MIT OR Apache-2.0.
- API: `reflink(from, to)`, `reflink_or_copy(from, to) -> Option<u64>`, `reflink_file`, `reflink_file_to_path`, `reflink_file_to_dir`, `check_reflink_support(from_dir, to_dir) -> ReflinkSupport`, plus `ReflinkBlockBuilder` / `ReflinkOp` for block ranges (Windows ReFS block cloning). Linux FICLONE (btrfs, XFS, bcachefs), macOS `clonefile` (APFS), Windows ReFS/Dev Drive.
- Gap: it clones into a NEW path; it does not wrap FIDEDUPERANGE (the kernel ioctl that byte-compares two existing ranges and shares extents only if identical, which is the race-free primitive duperemove/bees/rmlint `--dedupe` use). No maintained Rust crate wraps FIDEDUPERANGE as of today (searches for fideduperange/ficlone found only tiny or unrelated crates); it is ~50 lines over `libc`/`rustix` ioctl if wanted.
- Verdict: ADOPT for a new `Reflink` dedupe action: clone keeper to a temp name in the victim's directory, copy metadata, atomic rename over the victim. Add FIDEDUPERANGE later as a Linux-only "verified reflink" mode.

#### dupe-krill (kornelski/dupe-krill)

- Links: https://github.com/kornelski/dupe-krill , https://crates.io/crates/dupe-krill
- Version: crates.io 1.5.0 (2025-10-09); last GitHub release v1.4.8 (2022-09-26). 204 stars, 4 open issues. MIT.
- Library: `Scanner`, `RunMode`, `FileContent`, `JsonOutput`, `reflink`, `reflink_or_hardlink`, `LinkType`.
- Approach: hardlinks duplicates (dry-run by default); compares files lazily, hashing more of each file only as far as needed to split candidates, so big unique files are rarely read fully. Reflink support (FICLONE, clonefile, Windows) is its own small module.
- Verdict: IGNORE. Nice lazy-compare idea; nothing a dependency would give over reflink-copy + own pipeline.

#### ddh (darakian/ddh)

- https://github.com/darakian/ddh , 0.13.0 (2022-11-13), 495 stars, LGPL-3.0 (GitHub shows NOASSERTION). Last push 2025-08. Library exposes `deduplicate_dirs` and `fileinfo`. Report-only, no link actions. IGNORE.

#### yadf (jRimbault/yadf)

- https://github.com/jRimbault/yadf , 1.5.2 (2026-10-16), 69 stars, MIT. Burst of releases 1.4.4-1.5.2 in Oct 2026 (fdupes-compatible output, CLI regression tests). `lib.rs` doc: "This is a binary crate. You can use it as a library, but I wouldn't recommend it." IGNORE.

#### deduplicator (sreedevk/deduplicator)

- https://github.com/sreedevk/deduplicator , 0.3.1 (2025-07-19), 362 stars, MIT. TUI app. IGNORE.

#### rmlint (sahib/rmlint) and "successors"

- Links: https://github.com/sahib/rmlint , https://rmlint.readthedocs.io
- Version: v2.11.0 (2026-11-01), after v2.11.0-rc.0 (2026-09-18) and v2.10.4 (2026-10-28). Previously the project looked dormant (2.10.2 was 2023), so this is a genuine revival led by long-time contributors. 2,507 stars, 115 open issues. GPL-3.0, C + GLib.
- Features worth knowing: progressive size -> partial -> full hashing ("shredder"), paranoid byte compare mode, xattr checksum cache (`--xattr`, stores checksum + mtime in `user.rmlint.*`), `--treemerge` (duplicate directories), `--dedupe` (FIDEDUPERANGE), `--is-reflink`, JSON output and `--replay` to re-run decisions from a saved JSON, original-tagging (`//` separator) for "keep these". 2.11 adds `--hash-uniques`/`--hash-unmatched` (fully hash unique files too, useful to build an index), clone-hardlinks, a rewritten replay, and many fixes.
- "Successors": no Rust successor has emerged; fclones is the usual recommendation and czkawka the GUI one. rmlint itself is maintained again.
- Verdict: WATCH for interop only (e.g. an importer for `rmlint -o json` or its xattr checksums). Not embeddable (GPL, C).

#### jdupes (Codeberg) and fdupes

- jdupes: https://codeberg.org/jbruchon/jdupes , v1.31.3 (2026-10-20), MIT; GitHub repo is a 4-star stub after the 2023 move. Hash DB (`-y`) to skip re-hashing unchanged files, `-B` block-level dedupe (FIDEDUPERANGE on Linux, clonefile on macOS), partial-hash-first, byte-for-byte confirm by default. IGNORE as a dependency; useful as a performance and semantics benchmark.
- fdupes: https://github.com/adrianlopezroche/fdupes , v2.5.2 (2026-12-11), 3,053 stars; SQLite hash cache since 2.2. IGNORE (benchmark only).

#### Filesystem-level dedup: dduper, bees, duperemove

- dduper: https://github.com/Lakshmipathi/dduper , GPL-2.0. Rewritten from Python to Rust during 2026 (Cargo.toml 0.0.5, not published to crates.io), new ioctl csum backend so it no longer needs patched btrfs-progs, SQLite csum cache with indexes (Oct-Nov 2026). Reads btrfs's own checksum tree instead of re-reading data. btrfs-only.
- bees: https://github.com/Zygo/bees , v0.11 (2025-06-22), 1,068 stars, 173 open issues, GPL-3.0, C++. Background daemon doing block-level dedup on a whole btrfs filesystem with a fixed-size hash table.
- duperemove: https://github.com/markfasheh/duperemove , v0.15.2 (2025-05-14), last commit 2025-10, GPL-2.0, C. Extent-level dedup via FIDEDUPERANGE on btrfs/XFS, SQLite hashfile for incremental runs, accepts a file list on stdin.
- Verdict: IGNORE as dependencies. They solve "same bytes on one CoW filesystem" below the file layer; wupdedup solves "same file across disks and clouds". Mention in docs as complements, and optionally emit a file list that duperemove can consume (`--fdupes` style output) instead of re-implementing extent dedup.

### Hashing-pipeline comparison

| Tool | Stage 1 | Stage 2 | Stage 3 | Final | Hash fns | Cache |
|---|---|---|---|---|---|---|
| wupdedup today | none | none | none | full Blake3 of every file | Blake3 | none across runs (redb stores results, not reused) |
| fclones | size (+ dedupe hardlinks by inode) | prefix (~4 KiB) | suffix (~4 KiB) | full hash | metro128 default; xxh3, blake3, sha2, sha3 | sled, key (dev, inode, chunk len), validated by len + mtime |
| czkawka_core | size (+ optional hide hardlinks) | prehash head+tail 4 KiB | - | full hash | Blake3, CRC32, XXH3 | bincode file per tool, keyed by path, validated by size + mtime |
| dupe-krill | size | lazy incremental block hashing | - | until split or EOF | internal | none |
| rmlint | size | progressive partial hashes | - | full (or paranoid byte compare) | several (blake2b/sha/highway/metro...) | xattrs on the files |
| jdupes | size | partial hash | - | full + byte compare | xxhash64 / jodyhash | hash DB file |
| dduper | btrfs csum tree | - | - | block csums | crc32c (from fs) | SQLite |

Implication for wupdedup: for local sources, a size -> head+tail -> full pipeline typically cuts bytes read by an order of magnitude on photo libraries (most sizes are unique). For remote sources there is no cheap "prefix read": the size and provider hash (MD5 etc., see Area 2) come free with the listing, and any byte read is a ranged GET. So the pipeline should be index-driven: group by size across ALL sources first in redb, then only compute local hashes for files whose size collides with some other file anywhere, computing MD5 (to match provider hashes) and Blake3 (canonical) in the same pass.

### Safety of link/delete actions: practices to copy

1. Two-phase UX: `scan/group` writes a plan (JSON or redb table); `apply` consumes it. Both fclones and rmlint (`--replay`) do this; it makes dry-run, review and resume natural.
2. Re-verify at apply time: re-stat keeper and victim; abort the group if size/mtime/inode changed since the scan (fclones). For high-value data, optionally re-hash or byte-compare the pair right before acting (jdupes default, rmlint paranoid).
3. Never leave a gap: rename victim to a unique temp name in the same directory (bounded length to avoid ENAMETOOLONG, see fclones PR #377), create link/clone, delete temp; on failure rename back and report loudly if rollback fails (czkawka `make_hard_link`). wupdedup's Symlink action violates this today.
4. Respect devices: partition hardlink/reflink candidates by device id; never attempt cross-device links (fclones).
5. Keeper selection by explicit priority rules and "reference" roots that are never modified (czkawka reference folders, rmlint originals, fclones `--priority`/`--keep-path`). For wupdedup this maps naturally to "SmugMug/S3 is the source of truth; local copies are victims" or the reverse.
6. Prefer reflink over hardlink on CoW filesystems (independent files afterwards, no surprise shared writes), trash over unlink for deletes (`trash` crate, as czkawka does), and preserve metadata/xattrs when replacing (fclones `restore_metadata`/`restore_xattrs`).
7. Never auto-delete remote objects from a local-only verification; remote deletes should require provider-hash equality plus size equality and a separate confirmation.

### Reuse vs keep custom

Reuse (dependency):
- `reflink-copy` for a Reflink action (plus `check_reflink_support` to pick reflink vs hardlink per target directory).
- `image_hasher` 4.x (upgrade from 2.0) for perceptual hashes.
- `blake3` (already), plus `md-5` and possibly `xxhash-rust` (xxh3) for the cheap prehash stage.
- `trash` crate for recoverable local deletes.
- `walkdir` 3.x (or keep 2.5; note `jwalk` now says "use dua-core instead").

Reuse (copy patterns or code, MIT, with attribution):
- fclones: phase pipeline (size -> prefix -> suffix -> full), inode-based hardlink collapsing, (dev, inode, len, mtime) cache key, apply-time re-verification, device partitioning, temp-rename-then-link protocol, metadata/xattr restoration after reflink.
- czkawka_core: head+tail prehash, reference-roots concept, hardlink rollback with explicit error, trash-based delete.

Keep custom (the differentiator):
- The redb index spanning local disks, SmugMug and S3-like stores, with per-backend identity (path/object key/image key), provider hashes (MD5/SHA1/ETag) alongside Blake3, and incremental rescans.
- Cross-source grouping driven from the index (size first across all sources, then provider hash or locally computed hash), which none of the tools above can do: all of them assume every candidate is a locally readable file.
- The planner and policy layer: which copy is canonical (cloud vs local), what to do per source type (local: reflink/hardlink/trash; cloud: tag, move to album, or delete via API), plan persistence and audit log.
- Optional output adapters: fdupes/rmlint-style lists so users can hand local groups to duperemove/bees/jdupes for filesystem-level dedup instead of wupdedup re-implementing extent dedup.

### Concrete next steps for wupdedup (in priority order)

1. Fix the Symlink action to use temp-rename + rollback (correctness bug, not a feature).
2. Add an incremental cache check: skip re-hashing when (size, mtime, inode/dev) in redb match the current stat.
3. Restructure local scanning to stat-only walk -> size groups across all sources in redb -> head+tail prehash -> full Blake3 (+ MD5) only for survivors.
4. Add Hardlink and Reflink (reflink-copy) actions with device partitioning and apply-time re-verification; make apply consume a persisted plan.
5. Bump image_hasher to 4.x and walkdir to 3.x when touching those areas.

---

## T5 Area 2: Multi-cloud storage abstraction for wupdedup (state as of 2026-12-28)

### Current state in wupdedup

- `src/storage/mod.rs` defines `StorageStrategy { async fn scan_tree(&self, ctx) ; fn name() }` with impls `local`, `smugmug`, `smugmug_mock`. The trait is "walk a tree and push entries into redb", not a byte-level storage API.
- `object_store = 0.11` (features aws, gcp, azure) is in `Cargo.toml` but `rg object_store src` finds ZERO uses. It is a dead dependency (and 3 minor versions behind: latest is 0.14.3).
- The Jan 2023 README (origin/main, then Go "file-sage") rejected rclone because of: no uniform recursive listing, being tied to rclone's config format, and size/bloat; librclone was noted as the newer integration route.

### Server-side hash matrix (the key question: which backends avoid downloads)

| Backend | rclone hash | OpenDAL exposes it? | Notes |
|---|---|---|---|
| Local | all (computed) | n/a | wupdedup already Blake3s locally |
| SmugMug | no rclone backend | no service | API `ArchivedMD5` + `ArchivedSize` on Image/AlbumImage = MD5 of original upload (reported to match the local file) |
| Google Drive | md5, sha1, sha256 | NO (gdrive service requests only `id,name,mimeType,size,modifiedTime`) | Drive API `md5Checksum`, `sha1Checksum`, `sha256Checksum` |
| OneDrive | quickxor (sha1/sha256 only on some account types) | NO (hashes appear only in a test fixture) | QuickXorHash is useless for matching against MD5/Blake3 |
| Dropbox | dropbox content_hash | NO (struct field parsed, never mapped to Metadata) | Dropbox's block-SHA256 scheme; computable locally |
| Google Photos | none | no service | Since 2025-03-31 the Library API only lets apps read media they uploaded; no sizes without per-item HEAD. Effectively dead for scanning an existing library (Takeout is the only path) |
| iCloud Drive | none | no service | rclone `iclouddrive` backend exists (v1.69+), no hashes |
| pCloud | sha1, sha256 | not checked | |
| Box | sha1 | no service | |
| Backblaze B2 | sha1 | not checked | |
| S3 | md5 (ETag, single-part only) | etag/content_md5 | multipart ETags are not MD5 |
| Azure Blob | md5 | content_md5 | |
| Koofr / Jottacloud | md5 | not checked | |
| Proton Drive | sha1 | no service | |
| WebDAV | sha1 (some servers) | | |
| Mega | none | no service | |

Takeaway: MD5 is the common cross-provider denominator (SmugMug, GDrive, S3 single-part, Azure, Koofr, Jotta). wupdedup should store provider hashes (md5/sha1/sha256/quickxor/dropbox) as extra columns alongside Blake3, and compute MD5 (plus SHA1 cheaply) for local files so it can match remote files without downloading them.

### Options

#### 1. Apache OpenDAL
- Link: https://opendal.apache.org , https://github.com/apache/opendal , https://crates.io/crates/opendal
- Latest: 0.60.0 (2026-12-08); 0.59.x through Sep-Oct 2026. No 1.0 yet; 1.0 has been "in preparation" since the 2024 board reports and none of the 2026 board reports mention it. Breaking changes still land each minor release; MSRV 1.95.
- Maintenance: very active ASF top-level project, 40 committers / 23 PMC (Sep 2026 board report), steady releases, Rust core split into facade + per-service crates in mid-2026. Production users: Databend, RisingWave, GreptimeDB, sccache.
- License: Apache-2.0.
- Backend coverage: ~100 services incl. Gdrive, Onedrive, Dropbox, Pcloud, Koofr, YandexDisk, AliyunDrive, BaiduNetdisk, Seafile, Webdav, B2, S3 + clones, Azure, GCS, Sftp, Fs, and even Redb. NOT covered: iCloud, Google Photos, SmugMug, Box, Proton, Mega.
- Server-side hash: weak for consumer drives. `Metadata` has `content_md5()`, `etag()` and a new `checksum()` (RFC-6817 / RFC-9166, tracking issue #9182), but checksum work so far targets S3/GCS writes (GCS CRC32C merged to main 2026-11-27, not yet released). The gdrive, onedrive and dropbox services do not populate any hash (verified in `rust/services/*/src` on main). Would need upstream PRs.
- Relevance: medium. Gives free listing + auth-ish plumbing for the drive services, but OAuth token acquisition for drives is left to the caller (you pass refresh tokens), and the core value for a dedup tool (server hashes) is missing.
- Verdict: WATCH. Revisit when 1.0 ships and when RFC-9166 per-service checksum phases cover gdrive/onedrive/dropbox. A small upstream PR (request `md5Checksum` in gdrive) would be a cheap way to make it useful.

#### 2. object_store (arrow-rs-object-store)
- Link: https://github.com/apache/arrow-rs-object-store , https://crates.io/crates/object_store
- Latest: 0.14.3 (2026-12-13); 0.14.0 2026-06-22. Steady, conservative cadence under Apache Arrow.
- License: MIT/Apache-2.0.
- Coverage: object stores only (S3 and compatibles, GCS, Azure, local fs, memory, HTTP/WebDAV). No consumer drives, by explicit project scope.
- Server-side hash: `ObjectMeta.e_tag` only (S3 single-part ETag = MD5; Azure Content-MD5 not surfaced uniformly).
- Relevance: low. wupdedup's targets are SmugMug and consumer drives; currently an unused dependency.
- Verdict: IGNORE (and remove from `Cargo.toml`; re-add only if an S3/B2 scan target is actually wanted, and then prefer OpenDAL for uniformity).

#### 3. rclone as a backend (subprocess `lsjson`, rc API, or librclone)
- Link: https://rclone.org , https://github.com/rclone/rclone
- Latest: v1.76.1 (2026-12-09), v1.76.0 (2026-11-06). Very active, single dominant maintainer plus large contributor base. License MIT.
- Coverage: 70+ backends, the broadest anywhere, incl. Google Drive, OneDrive, Dropbox, Box, pCloud, iCloud Drive, Google Photos, Proton Drive, Mega, B2, S3, SFTP, WebDAV. No SmugMug backend.
- Server-side hash: best available; `rclone lsjson -R --hash --hash-type MD5 --files-only --no-mimetype` returns provider-native hashes where the backend stores them (table above) and only computes them for local/SFTP. The `hasher` overlay (experimental, since v1.57) can emulate and persist hashes in a bolt DB for backends without them, but only by reading the data once.
- Integration routes:
  - Subprocess `rclone lsjson` streaming JSON: simplest, no build coupling, user's existing `rclone.conf` and OAuth flows reused. Recommended route.
  - `rclone rcd` + HTTP rc API (`operations/list` with `opt.recurse`, `opt.showHash`): good for long-running use; Rust client `rclone-sdk` (OpenAPI-generated, v1.74.1) exists, maturity unverified.
  - librclone via Rust crate `librclone` 0.9.0 (2025-02-12, builds rclone v1.69, Linux/macOS only, requires Go toolchain at build time): stale and painful under Nix; IGNORE.
- rclone's own `dedupe --by-hash`: finds identical-content files within ONE remote; it cannot dedupe across remotes or against local/SmugMug, and has destructive modes. Useful as a reference, not a replacement for wupdedup.
- 2023 objections revisited: recursive listing is now handled transparently (ListR when supported, otherwise rclone walks for you); config coupling becomes a feature (reuse existing auth); bloat is irrelevant as an external binary.
- Relevance: high, as an additional `StorageStrategy` implementation (`RcloneStrategy { remote }`), not as a replacement for the trait.
- Verdict: ADOPT (via subprocess `lsjson`, behind the existing trait).

#### 4. cloudset (new contender)
- Link: https://github.com/gicek/cloudset , https://crates.io/crates/cloudset
- Latest: 0.7.0 (2026-12-18); first published 2026-11-19; 163 total downloads. MIT OR Apache-2.0.
- Coverage: WebDAV, Nextcloud, Dropbox, OneDrive, Google Drive, sans-IO (you supply the HTTP client), includes OAuth begin helpers and in-memory test servers.
- Server-side hash: not verified.
- Relevance: interesting design (sans-IO fits a testable CLI, and it handles OAuth which OpenDAL does not), but six weeks old with one author.
- Verdict: WATCH (re-check in 6 months for adoption and hash exposure).

#### 5. Others considered
- `librclone` / `librclone-sys` crates: IGNORE (see above).
- /n software Cloud Storage Rust Edition: commercial, closed; IGNORE.
- Apps built on these (DriveCraft on rclone, nsh-opendal on OpenDAL, unifs): reference only; IGNORE.
- Google Photos via any library: IGNORE; API no longer exposes a user's existing library (use Google Takeout export + local scan).

### Implications for wupdedup

1. Keep the `StorageStrategy` trait; it is a tree-scan abstraction above any byte-storage library, and neither OpenDAL nor rclone replaces SmugMug support (no backend exists in either).
2. Add an `RcloneStrategy` that streams `rclone lsjson -R --hash --files-only --no-mimetype <remote:>` into redb; this instantly covers GDrive, OneDrive, Dropbox, iCloud, Box, pCloud, B2, S3 etc. with server-side hashes and zero downloads.
3. Extend the redb schema: store provider hashes (md5, sha1, sha256, quickxor, dropbox) per entry, and compute MD5 (plus SHA1) for local files next to Blake3; use SmugMug `ArchivedMD5`/`ArchivedSize` so SmugMug-vs-local matching needs no downloads either.
4. Remove the unused `object_store = 0.11` dependency now; do not adopt OpenDAL until it hits 1.0 and its drive services surface checksums.
5. Treat Google Photos as Takeout-only and OneDrive as size+name heuristics unless the account exposes sha1/sha256; flag "hashless" backends (iCloud, Mega, Photos) as needing a download-and-Blake3 fallback.

### Sources
- https://crates.io/crates/opendal , https://docs.rs/opendal/latest/opendal/services/index.html , https://docs.rs/opendal/latest/opendal/struct.Metadata.html
- https://www.apache.org/foundation/board/minutes/OpenDAL.html , https://opendal.apache.org/blog/2025/03/01/2025-roadmap/
- https://github.com/apache/opendal/issues/5549 , https://github.com/apache/opendal/issues/9182
- OpenDAL source on main: rust/services/{gdrive,onedrive,dropbox}/src/*.rs (grepped 2026-12-28)
- https://crates.io/crates/object_store , https://github.com/apache/arrow-rs-object-store
- https://rclone.org/overview/ , https://rclone.org/commands/rclone_lsjson/ , https://rclone.org/commands/rclone_dedupe/ , https://rclone.org/hasher/ , https://rclone.org/googlephotos/ , https://github.com/rclone/rclone/releases
- https://crates.io/crates/librclone , https://github.com/rclone/rclone/blob/master/librclone/README.md
- https://crates.io/crates/cloudset
- https://dgrin.com/discussion/253308/smugmug-api-v2-0-md5-sum-changes-after-upload , https://github.com/tommyblue/smugmug-backup/blob/main/json_structs.go

---

## T5 Area 3: Photo/video platforms and APIs (state as of 2026-12-28)

Context: wupdedup (Rust) scans local fs + SmugMug (`smugmug = "0.6"` in Cargo.toml), hashes with Blake3, stores metadata in redb, dedupes. The question is which sources it can realistically read, what hash info each one exposes, whether to lean on Immich, and whether ingesting Takeout/exports beats live APIs.

Cross-cutting fact: **no cloud photo service returns a Blake3 hash.** Most return MD5, SHA-1, or a hash scheme of their own, or nothing at all. To match remote items against local files WITHOUT downloading them, wupdedup must compute and store the provider-native hashes (MD5, SHA-1, Dropbox content_hash, OneDrive quickXorHash) for local files next to Blake3.

### Summary table

| Source | API reality | Auth | Content hash exposed | Bulk path | Verdict |
|---|---|---|---|---|---|
| SmugMug | Full API v2, read your whole library | OAuth 1.0a (HMAC-SHA1) | ArchivedMD5 + ArchivedSize per image | API walk; originals via ArchivedUri | ADOPT (already in) |
| Google Photos | Library API is app-created-only since 2025-03-31; Picker is user-driven | OAuth 2 | None | Google Takeout (zip/tgz + JSON sidecars) | ADOPT via Takeout; IGNORE the APIs |
| Amazon Photos | No public API; cookie-based internal API only | Browser cookies (unofficial) | md5 in internal node metadata (unofficial, unverified now) | Desktop app "download all", or the unofficial `amazon-photos` scraper | WATCH (export folder ingestion only) |
| iCloud Photos | No public API; icloudpd emulates the web client | Apple ID + 2FA (ADP needs `--adp-web-access`) | No standard hash (opaque fingerprint only) | icloudpd to a folder; osxphotos on a Mac | ADOPT via icloudpd/osxphotos output folder |
| OneDrive | Microsoft Graph, full | OAuth 2 | quickXorHash (always), sha1Hash (Personal, no longer guaranteed) | Graph / rclone | WATCH (rclone covers it) |
| Dropbox | API v2, full | OAuth 2 | content_hash (SHA-256 over 4 MiB blocks), guaranteed | API / rclone | WATCH (rclone covers it) |
| Flickr | API exists; keys for Pro only; free accounts capped at 1024px downloads | OAuth 1.0a | None | "Flickr Data" account export (zip with originals) | IGNORE live; ingest export if ever needed |
| Immich (self-hosted) | Rich REST API, API keys | API key | `checksum` = SHA-1 (base64) for uploads; for external libraries it is the PATH hash (`sha1-path`) | API, or point it at a folder | ADOPT as downstream target / UI |
| PhotoPrism | REST API | Session/app passwords | SHA-1 per file (`/api/v1/files/{hash}`) | Originals folder on disk | WATCH |
| Ente | E2EE; no plaintext server API | Account login (SRP) | None server-side (encrypted) | `ente photos export` CLI (decrypted, incremental) | IGNORE live; ingest export folder |

### SmugMug

- **API access:** API v2 at `https://api.smugmug.com/api/v2` is still the only API. It has no webhooks or change feed, so you can only poll and walk. Getting a key reportedly needs an active subscription.
- **Auth:** OAuth 1.0a only (HMAC-SHA1 or PLAINTEXT over HTTPS). There are no bearer tokens or PATs. Access tokens never expire until revoked. Private galleries need `Access=Full`. Uploads only accept OAuth params in the Authorization header.
- **Hash/metadata:** the Image object carries `ArchivedUri`, `ArchivedMD5` and `ArchivedSize`, confirmed in the local crate source (`~/.cargo/registry/src/.../smugmug-0.6.0/src/v2/image.rs:56-63`). The crate's own tests compare the downloaded bytes against archived_md5. A third-party connector PR confirms that originals downloaded from a real private account matched ArchivedMD5. The object also has Date (upload date) and LastUpdated fields, and EXIF/IPTC metadata through a separate endpoint. Videos are Image objects too: the largest rendition comes via ImageSizeDetails, and its ArchivedMD5 coverage is unconfirmed.
- **Rate limits:** no published numeric limit, only rate-limit headers. The crate exposes them.
- **Crate (`smugmug`, cch71/smugmug_rs):** actively maintained. Versions: 0.6.0 (2025-04), 0.7.0 (2025-11), 0.10.0 (2026-11-03), 0.11.0 (2026-11-27). The project is tiny (1 star, about 4.8k downloads), so expect bus-factor risk. wupdedup pins 0.6, **five releases behind**. It covers users, nodes, albums, images-with-EXIF paging, archive download, video download and raw GET/PATCH/POST. It is dual MIT/Apache.
- **Bulk path:** the API walk is fine. There is no account-export zip.
- **Verdict: ADOPT** (already integrated). Store `ArchivedMD5`+`ArchivedSize` in redb and compute MD5 for local files so matching needs no download. Bump to 0.11 and check the changelog for breaking changes.
- Links: https://api.smugmug.com/api/v2/doc/reference/index.html , https://github.com/cch71/smugmug_rs , https://crates.io/crates/smugmug , https://github.com/webOS-ports/luneos-synergy-connectors/pull/12

### Google Photos

- **API access:** since **2025-03-31** the Library API only lists, searches and downloads media and albums **the app itself created**. The `photoslibrary.readonly`, `photoslibrary.sharing` and `photoslibrary` scopes were removed, and calls that need them get 403. The **Picker API** needs the user to pick items in a Google-hosted UI for each session. Its results carry no album reference, media URLs expire after 60 min, and a reported cap is about 2,000 items per pick. It cannot do "whole library" or "everything in this album going forward".
- **Auth:** OAuth 2 (Google Cloud project, consent screen).
- **Hash/metadata:** the API exposes no content hash, which makes it useless for dedup anyway.
- **Bulk path:** **Google Takeout** gives ZIP/TGZ archives of originals (often with Google re-encoding or "edited" variants) plus `*.supplemental-metadata.json` sidecars: taken date, GPS, description, favorite/archived/trashed, albums, people. Gotchas: sidecar names are truncated at roughly 46-51 chars (`.supplemen.json`, `.suppl.json`, `(1).json` variants), and a photo and its sidecar can land in different archives. Album folders duplicate the year folders (the same bytes appear twice). Tooling: `immich-go upload from-google-photos` streams straight from the zips and matches sidecars across zips. Immich docs recommend it. GooglePhotosTakeoutHelper (GPTH) Neo writes the metadata back into the files.
- **Verdict: ADOPT Takeout ingestion, IGNORE the live APIs.** Takeout ingestion is the only workable Google path. wupdedup could read the archives in place (zip/tar streaming plus Blake3) without extracting them, which suits a nearly full disk.
- Links: https://developers.google.com/photos/support/updates , https://developers.googleblog.com/en/google-photos-picker-api-launch-and-library-api-updates/ , https://github.com/simulot/immich-go , https://www.foliosort.app/google-photos/takeout-json-files

### Amazon Photos

- **API access:** **there is no public API**. Amazon staff confirmed it in 2023, and the PhotoMigrator maintainer closed an Amazon support request in Nov 2026 for that reason. The only programmatic route is the internal Drive API with browser session cookies: the `amazon-photos` PyPI package (its docs say "endpoints valid Dec 2023") and a 2025-26 open-source migration pipeline (yairneumann11/amazon-photos-migration) with roughly 1 h sessions. Both are brittle and may break the ToS.
- **Hash/metadata:** historically the internal Cloud Drive node JSON had `contentProperties.md5`. I did not verify that it still exists in 2026.
- **Bulk path:** the Amazon Photos desktop app "download all" to a folder, or the web UI (1,000-item selections, huge zips).
- **Verdict: WATCH.** Do not build a live connector. Treat a desktop-app download folder as a local source. Revisit if Amazon ships an API.
- Links: https://github.com/jaimetur/PhotoMigrator/issues/1215 , https://pypi.org/project/amazon-photos/ , https://medium.com/@yairneumann11/how-i-migrated-143-000-photos-from-amazon-to-google-without-writing-a-single-line-of-code-myself-a5f37f58a17d

### iCloud Photos

- **API access:** no public API. **icloudpd** (Python, very active: 1.37.0 released 2026-12-27) emulates the iCloud web client. You must turn on "Access iCloud Data on the Web". **Advanced Data Protection is now supported** through `--adp-web-access` (landed Oct-Nov 2026, likely first in 1.33.0, not confirmed in the changelog). It also supports FIDO security keys. A native Swift port (iStorry/icloudpd) exists for macOS 26+. **osxphotos** (Mac only for most features) exports from a local Photos library with originals, edits, Live Photo movies, RAW pairs and sidecars. It can force iCloud downloads (`--download-missing`), and keeps an incremental export DB.
- **Auth:** Apple ID + 2FA, with sessions that expire periodically.
- **Hash/metadata:** iCloud records carry an opaque resource fingerprint, not a standard MD5/SHA, so treat it as unusable for cross-source matching. Hash the downloaded file yourself.
- **Verdict: ADOPT indirectly.** Run icloudpd (or osxphotos on a Mac) to a folder and let wupdedup scan that folder as a local source. A Rust reimplementation of the iCloud web auth is not worth it.
- Links: https://github.com/icloud-photos-downloader/icloud_photos_downloader , https://github.com/icloud-photos-downloader/icloud_photos_downloader/issues/687 , https://pypi.org/project/icloudpd/ , https://github.com/RhetTbull/osxphotos

### OneDrive (incl. photos)

- **API access:** Microsoft Graph gives full read of the drive, and photos are just files. Delta queries let you scan incrementally.
- **Auth:** OAuth 2 (Entra app registration).
- **Hash:** `file.hashes.quickXorHash` (base64, the only hash guaranteed on both Personal and Business). `sha1Hash` on Personal was deprecated in July 2023 and still shows up on some items without a guarantee.
- **Bulk path:** Graph, rclone, or the sync client to a local folder.
- **Verdict: WATCH.** Prefer `rclone lsjson --hash` to list remote files with quickXorHash over writing a Graph client. wupdedup only needs a quickXorHash implementation for local files to match without downloading.
- Links: https://learn.microsoft.com/en-us/onedrive/developer/rest-api/resources/hashes , https://devblogs.microsoft.com/microsoft365dev/deprecation-of-sha1hash-on-onedrive-personal/

### Dropbox (incl. camera uploads)

- **API access:** API v2 gives full read. There is no separate photos API.
- **Auth:** OAuth 2 (scoped apps).
- **Hash:** `content_hash` in FileMetadata: SHA-256 of each 4 MiB block, concatenated, then SHA-256 again, as hex. Dropbox says it is always present and its algorithm will not change. Reference hasher: dropbox/dropbox-api-content-hasher.
- **Verdict: WATCH.** Same approach as OneDrive: use rclone for listing and implement content_hash locally (trivial). That gives a no-download match.
- Links: https://docs.dropboxapi.com/dropbox-api/docs/technical-reference/content-hash , https://github.com/dropbox/dropbox-api-content-hasher

### Flickr (owned by SmugMug)

- **API access:** the API still exists, but **only Pro subscribers can get API keys**. Since 2025-05-15, originals and large sizes (>1024px) from **free** accounts cannot be downloaded through the API, and that applies to the owner too. Free accounts cannot download their videos either, and are capped at 1,000 items / 50 non-public.
- **Auth:** OAuth 1.0a.
- **Hash:** none exposed.
- **Bulk path:** account settings > "Flickr Data" request gives zips of the originals, and it works for free accounts too.
- **Verdict: IGNORE as a live source.** If there is an old Flickr account, request the data export once and scan it as a folder.
- Links: https://www.flickrhelp.com/hc/en-us/articles/4404070036884-Flickr-API , https://www.flickrhelp.com/hc/en-us/articles/4404079715220-Download-permissions

### Immich (self-hosted)

- **State:** very active. **v4.0.0 shipped 2026-12-18** and v4.0.1 on 2026-12-21, adding resumable uploads, keyset cursor pagination, a SigLIP2 default model, faster external-library scanning ("walkrs"), and FUTO Backups beta. It has a rich OpenAPI REST API with API-key auth, and generated clients exist.
- **Duplicate detection:** it is **semantic only**: Euclidean distance between CLIP/SigLIP embeddings (pgvector/VectorChord), default `maxDistance` 0.01, scoped per user. `GET /api/duplicates` returns groups. Exact-byte dedup happens at upload: `POST /api/assets/bulk-upload-check` with SHA-1. The API has no search-by-image (immich-clip-probe works around that). Third-party tooling such as ImmichMerge reads embeddings and `duplicateId` groups straight from the DB.
- **Checksum trap:** the asset `checksum` (base64 SHA-1) is a **content** SHA-1 only for uploaded assets (`checksumAlgorithm = sha1`). **External-library assets store sha1 of the PATH** (`sha1-path`, deprecated but still current). Requests to switch to content hashes (#29396/#29397, Jun 2026) are blocked by a unique index on (owner, library, checksum). A maintainer reconfirmed this on 2026-12-16 (#34144). So you cannot use Immich as a hash oracle for external libraries.
- **Integration options:**
  1. **wupdedup as the canonical dedup pass upstream of Immich:** coalesce and dedupe exact copies (Blake3) across sources into one tree, then mount that tree into Immich as an external library (read-only) for UI, faces, maps and near-duplicate review. This is the cleanest split.
  2. **wupdedup feeding Immich by upload** (as immich-go does): Immich then holds a content SHA-1 and its own exact dedup. That duplicates storage and gives up the "files stay where they are" model.
  3. **Reading from Immich:** the API's content SHA-1 for uploaded assets plus duplicate groups could feed wupdedup's report. That is useful for "is this already in Immich?" checks (compute SHA-1 locally and call bulk-upload-check).
- **Verdict: ADOPT as the UI and similarity layer. Do NOT build a wupdedup UI or perceptual-hash/CLIP similarity.** Keep wupdedup focused on exact identity, provenance across sources, and coalescing.
- Links: https://github.com/immich-app/immich/releases , https://github.com/immich-app/immich/issues/29397 , https://github.com/immich-app/immich/issues/34144 , https://github.com/dhcgn/immich-clip-probe , https://github.com/ptr727/ImmichMerge

### PhotoPrism (self-hosted)

- **State:** active (latest build 2026-12-23). It detects exact duplicates at index time by SHA-1 + size and skips them. A REST endpoint and search filter for duplicates were committed in Mar 2026 (issue #1308), but I could not confirm they shipped in a release. The API addresses files by SHA-1 (`/api/v1/files/{hash}`), which makes it easy to cross-reference if wupdedup also stores SHA-1. It has no semantic near-duplicate grouping comparable to Immich's.
- **Verdict: WATCH.** It is a viable alternative front end, and its SHA-1 keying is handy, but Immich has the momentum and better similarity features.
- Links: https://docs.photoprism.app/user-guide/library/duplicates/ , https://github.com/photoprism/photoprism/issues/1308 , https://docs.photoprism.app/release-notes/

### Ente (cloud or self-hosted)

- **State:** end-to-end encrypted (E2EE), so the server ("museum") cannot see content or metadata, and it can neither expose hashes nor dedupe server-side. The official **`ente photos export`** CLI (ente-cli v0.4.9, 2026-12-16) writes a decrypted, incremental export to a folder and works against self-hosted endpoints. A Dec 2026 test showed a byte-exact SHA-256 round trip. A third-party fork (dhcgn/ente-cli) adds client-side dedup.
- **Verdict: IGNORE as a live source.** Scan the CLI export folder like any other local folder.
- Links: https://github.com/ente-io/ente , https://dev.to/selfhostpilot/ente-self-hosted-five-containers-one-file-you-canx27t-read-3f2g

### Takeout/export ingestion vs live APIs

Only three sources give wupdedup a live, server-side content hash: SmugMug (MD5), OneDrive (quickXorHash) and Dropbox (content_hash). For Google, Amazon, iCloud, Flickr and Ente the realistic path is an **export or downloader into a folder or archive**, which wupdedup then hashes itself. Reading archives in place (zip/tgz streaming) matters, both because Takeout is archive-shaped and because the disk is nearly full. An "export source" type that keeps provenance (which service, which export date, sidecar metadata) is worth more than more live connectors.

### Implications for wupdedup

1. Store provider-native hashes next to Blake3 (MD5 for SmugMug, SHA-1 for Immich/PhotoPrism, quickXorHash for OneDrive, content_hash for Dropbox). Computing them all in one read pass over a local file is cheap and enables no-download matching.
2. Keep SmugMug as the one first-class live connector. Bump `smugmug` 0.6 to 0.11 (actively maintained, but a single small maintainer) and key its matching on ArchivedMD5+ArchivedSize.
3. Add an "archive/export source" (Google Takeout zip/tgz with JSON sidecars, Flickr Data zips) that streams archives in place, rather than chasing the dead Google Library API or Amazon's absent API.
4. For iCloud, Amazon and Ente, delegate the download to icloudpd/osxphotos, the Amazon desktop app or ente-cli, and treat the output as a tagged local source. For OneDrive and Dropbox, consider `rclone lsjson --hash` instead of native clients.
5. Do not build a UI or perceptual similarity. Coalesce and exact-dedupe into one canonical tree, then hand it to Immich as an external library. Remember that Immich's external-library checksums are path-based, so wupdedup remains the content-identity authority.

---

## Area 4: Near-duplicate / similarity detection in Rust (state as of 2026-12-28)

Context: wupdedup (`/home/tim/src/wupdedup`) does exact dedup via Blake3, stores state in `redb` 2.2, and declares `image = "0.25"` + `image_hasher = "2.0"` in Cargo.toml, but `rg image_hasher src` finds NO usage: the perceptual-hash dependency is currently dead weight.

Versions and dates come from the crates.io API (queried 2026-12-28); "dl90" = downloads in the last 90 days. Perf numbers marked (est.) are order-of-magnitude estimates from model size/FLOPs, not measured here.

### 1. Perceptual image hashing (pragmatic tier)

| Option | Latest | License | Notes | Verdict |
|---|---|---|---|---|
| [image_hasher](https://github.com/qarmin/img_hash) (qarmin fork of img_hash) | 4.0.2, 2026-12-22 (4.0.0 2026-12-12; 3.1.1 2026-02) | MIT OR Apache-2.0 | Very active (czkawka author), dl90 634k. aHash, dHash (Gradient), pHash (DCT), Blockhash, configurable hash size. Requires `image >=0.25,<0.26`. New in 4.x: optional `unstable_imagia` backend and `fast_image_unstable` (fast_image_resize) feature; hashes from different backends/resize paths are NOT comparable, so pin features. MSRV 1.96. Hash compute is sub-ms; decode dominates. | ADOPT (bump 2.0 to 4.x) |
| [img_hash](https://github.com/abonander/img_hash) | 3.2.0, 2021-05 | MIT OR Apache-2.0 | Abandoned upstream; old image version. | IGNORE |
| [blockhash](https://github.com/jaehl/blockhash) | 1.0.0, 2024-04 | MIT | Standalone Blockhash.io; image_hasher already includes Blockhash. | IGNORE |
| [imghash](https://github.com/YannickAlex07/imghash-rs) | 2.0.0, 2026-04 | MIT | Small (dl90 1.4k), aHash/dHash/pHash. Redundant. | IGNORE |
| [image-compare](https://github.com/ChrisRega/image-compare) | 0.5.0, 2025-08 | MIT | SSIM/RMS pixel compare. Useful only as an optional second-stage verifier on candidate pairs, too slow for all-pairs. | WATCH |
| PDQ: [pdq-rs](https://github.com/giddyos/pdq-rs) | 1.0.0, 2026-03 | MIT (vendors Meta C++, BSD) | Bindings to Meta ThreatExchange C++; 256-bit hash + quality score (below ~50 = unreliable); dihedral (8 orientations) variant handles rotated/flipped copies. Needs C++ toolchain. | WATCH |
| PDQ: [3esmit/rust-pdq](https://github.com/3esmit/rust-pdq) (+ [rust-vpdq](https://github.com/3esmit/rust-vpdq)) | git only, 2026 | see repo | Pure Rust, claims bit-exact vs ThreatExchange and 1.3-2.3x faster than the C++; 8 orientations from one DCT. Not on crates.io; tiny project. | WATCH |
| PDQ: [pdqhash](https://github.com/darwinium-com/pdqhash) | 0.1.1 on crates.io (2022) | Apache-2.0 | Older pure-Rust port, stale. | IGNORE |
| [pdq (meistrari)](https://github.com/meistrari/pdq) | 0.5.1, 2026-07 | Artistic-2.0 | Low usage (dl90 286), unusual license. | IGNORE |
| [bk-tree](https://github.com/eugene-bulkin/rust-bk-tree) | 0.5.0, 2023-03 | MIT | Hamming-metric search tree; czkawka uses it for image hash matching. Stale but tiny and stable. Alternative: brute-force popcount over sorted buckets (fine below ~200k images) or multi-index hashing. | ADOPT (or hand-roll) |

Why PDQ is only WATCH: PDQ is more robust than 64-bit pHash (256 bits, quality gate, rotation-aware), but for a personal library the main near-dup classes are resized/re-encoded/EXIF-stripped copies across clouds, which 64-bit pHash/dHash already catch. Revisit if rotated copies (Google Photos "rotate" edits) produce many misses.

### 2. Video fingerprinting

| Option | Latest | License | Notes | Verdict |
|---|---|---|---|---|
| [similario_core](https://github.com/qarmin/similario) | 0.2.1, 2026-07 | MIT (lib/CLI) | czkawka author's new engine (2026-05). ffmpeg/ffprobe on PATH; 5 windows x 16 frames of 16x16 gray, 3D DCT -> 1000-bit hash; duration bucketing (+-20%), sub-clip alignment, anti-daisy-chain clustering. Now used by czkawka_core 12 instead of vid_dup_finder_lib. Young (4 commits, AI-assisted), but best-designed option. | WATCH (strong candidate for phase 2) |
| [vid_dup_finder_lib](https://github.com/Farmadupe/vid_dup_finder_lib) | 0.4.0, 2025-04 | MIT OR Apache-2.0 | ffmpeg CLI or optional GStreamer; spatio-temporal DCT hash. Quiet since 2025-04; czkawka dropped it. | WATCH (fallback) |
| [videohash](https://github.com/Veercodeprog/videohash) | 0.1.1, 2024-09 | MIT | dl90 = 8. | IGNORE |
| [ffmpeg-sidecar](https://github.com/nathanbabcock/ffmpeg-sidecar) | 2.7.1, 2026-11 | MIT | Drive ffmpeg CLI as subprocess; no linking. Good way to grab N keyframes and reuse image_hasher per frame (cheap DIY video hash). | ADOPT (if DIY) |
| [ffmpeg-next](https://github.com/zmwangx/rust-ffmpeg) | 9.1.0, 2026-11 | WTFPL (links LGPL/GPL ffmpeg) | In-process libav bindings; build friction, FFmpeg version coupling. | IGNORE (prefer sidecar) |
| vPDQ ([rust-vpdq](https://github.com/3esmit/rust-vpdq)) | git only | - | Per-second PDQ, segment matching. | WATCH |

Pragmatic video approach: (a) exact Blake3 first; (b) metadata prefilter (duration within +-1 s, creation time, resolution); (c) frame hashes at fixed fractions of duration. Phone videos re-encoded by Google Photos/OneDrive keep duration, so duration bucketing is a very strong filter.

### 3. Audio fingerprinting

| Option | Latest | License | Notes | Verdict |
|---|---|---|---|---|
| [rusty-chromaprint](https://github.com/darksv/rusty-chromaprint) | 0.3.0, 2024-10 | MIT | Pure-Rust Chromaprint port, dl90 251k, used by czkawka/similario_core for similar music (decode via symphonia). | WATCH (only if music dedup is in scope) |
| [chromaprint](https://github.com/jameshurst/rust-chromaprint) | 0.2.0, 2022 | MIT | C bindings, stale. | IGNORE |

### 4. Embedding-based near-dup (advanced tier)

Model notes (est.): CLIP ViT-B/32 vision tower ~88M params, ~350 MB fp32 (~90 MB int8), 512-d, ~4.4 GFLOPs/image -> roughly 15-40 ms/image on a modern 8-core CPU with ONNX Runtime batched, 2-3x slower in candle CPU. MobileCLIP-S0/S1 image encoder ~11-20M params -> a few ms/image. DINOv2 ViT-S/14 ~21M params, 384-d, better at instance-level "same scene" similarity than CLIP (CLIP is semantic: two different sunset photos can fall under Immich's 0.01 threshold). SigLIP2 B/16 ~93M vision params, 768-d. At 100k photos: ~1 h CPU for ViT-B, minutes for MobileCLIP; image decode (HEIC ~50-130 ms for 12 MP) is often the bigger cost.

| Option | Latest | License | Notes | Verdict |
|---|---|---|---|---|
| [fastembed-rs](https://github.com/Anush008/fastembed-rs) | 8.1.2, 2026-12-25 | Apache-2.0 | Highest-level path: `ImageEmbedding` with clip-ViT-B-32-vision (512-d, default), resnet50, Unicom ViT-B/16 and B/32, nomic-embed-vision-v1.5. Uses ort; downloads ONNX from HF on first use. No quantized image models listed. Very active. | WATCH (adopt for phase 2 prototype) |
| [ort](https://github.com/pykeio/ort) | 2.0.0-rc.15, 2026-10-19 | MIT OR Apache-2.0 | ONNX Runtime bindings; fastest CPU inference, int8 support, optional CUDA/DirectML/CoreML. Still RC after years (API stable in practice); downloads/links prebuilt onnxruntime C++ lib, which complicates Nix builds. | WATCH |
| [candle](https://github.com/huggingface/candle) | 0.11.1, 2026-10-31 | MIT OR Apache-2.0 | Pure Rust, safetensors; candle-transformers has CLIP, SigLIP, MobileCLIP, DINOv2 with examples. No C++ runtime (easy Nix), slower CPU than ort. | WATCH (best for pure-Rust/Nix) |
| [burn](https://github.com/tracel-ai/burn) | 0.22.1, 2026-12-21 | MIT OR Apache-2.0 | Full framework; ONNX import is codegen-based and model coverage is uneven. Overkill here. | IGNORE |
| [rten](https://github.com/robertknight/rten) | 0.28.0, 2026-11 | MIT OR Apache-2.0 | Pure-Rust ONNX runtime, active; alternative to ort with no C++ dependency. | WATCH |
| [tract](https://github.com/snipsco/tract) | 0.23.12, 2026-12 | MIT OR Apache-2.0 | Pure-Rust ONNX/NNEF, mature; slower on transformer ViTs than ort. | WATCH |

### 5. Vector indexes

Scale reality: a personal library is 10^4-10^6 items. 512-d f32 = 2 KB/vector, so 100k = 200 MB; exact brute-force cosine over 100k is ~50M multiply-adds per query, i.e. all-pairs dedup in minutes with SIMD. An ANN index is optional below ~200k.

| Option | Latest | License | Notes | Verdict |
|---|---|---|---|---|
| [usearch](https://github.com/unum-cloud/USearch) | 2.26.6, 2026-10-31 | Apache-2.0 | HNSW, f16/i8/binary quantization, Hamming metric (can index pHash/PDQ bits too), save/mmap single file. C++ core via cxx. Fits alongside redb. | ADOPT (when embeddings land) |
| [hnsw_rs](https://github.com/jean-pierreBoth/hnswlib-rs) | 0.3.5, 2026-10 | MIT/Apache-2.0 | Pure Rust HNSW, active; good no-C++ alternative. | WATCH |
| [instant-distance](https://github.com/InstantDomain/instant-distance) | 0.6.1, 2023-06 | MIT OR Apache-2.0 | Stale. | IGNORE |
| [arroy](https://github.com/meilisearch/arroy) | 0.9.0, 2026-10 | MIT | Annoy-style on LMDB (heed); different KV store than redb. | IGNORE |
| [LanceDB](https://github.com/lancedb/lancedb) | 0.42.1, 2026-11 | Apache-2.0 | Embedded columnar vector DB; heavy (Arrow/DataFusion), big compile. Overkill for a CLI. | IGNORE |
| [sqlite-vec](https://github.com/asg017/sqlite-vec) | 0.1.9, 2026-05 | MIT/Apache-2.0 | Brute-force vectors in SQLite; wupdedup uses redb, not SQLite, and releases slowed. | IGNORE |
| [hora](https://github.com/hora-search/hora) | 0.1.1, 2021 | Apache-2.0 | Dead. | IGNORE |

### 6. How the reference apps do it

- [czkawka / krokiet](https://github.com/qarmin/czkawka) (czkawka_core 12.0.2, 2026-09, MIT): similar images = image_hasher (^3.0) hashes (configurable algorithm/size) + bk-tree Hamming search + fast_image_resize; similar videos = similario_core (ffmpeg at runtime); similar music = rusty-chromaprint + symphonia; RAW via rawler 0.7 (libraw-rs optional); HEIC via optional libheif-rs ^2 (README also claims pure-Rust HEIC by default); JPEG XL via jxl-oxide. Closest blueprint for wupdedup: all local, no ML.
- [Immich](https://docs.immich.app/administration/system-settings/): duplicate detection = CLIP embeddings (default ViT-B-32 openai; SigLIP2 options) in Postgres + VectorChord, cosine maxDistance default 0.01 (range 0.001-0.1). Known limits: CLIP is semantic (false positives on similar scenes; tight crops miss), burst frames sit at 0.05-0.17 so they are not grouped ([discussion #32805](https://github.com/immich-app/immich/discussions/32805)); index rebuild bug after model change ([#34302](https://github.com/immich-app/immich/issues/34302)). Python ML service, not Rust.
- [PhotoPrism](https://docs.photoprism.app/developer-guide/metadata/perceptual-hashes/): computes a small perceptual "diff" hash for sorting by similarity only; docs say it is not precise enough for stacking/dedup; no near-dup UI; exact-duplicate REST/search work ([#1308](https://github.com/photoprism/photoprism/issues/1308)) appeared in 2026 commits but unclear if released. Not a model to copy.

### 7. HEIC / RAW / other decoding

| Option | Latest | License | Notes | Verdict |
|---|---|---|---|---|
| [libheif-rs](https://github.com/Cykooz/libheif-rs) | 3.1.0, 2026-12-18 (libheif 1.23.7) | MIT (libheif LGPL-3, libde265 LGPL-3) | De-facto standard, dl90 743k. `integration::image` (since 2.5.0) registers a decoder hook so `image::open("x.heic")` just works. `embedded-libheif` feature statically builds libheif; on Nix simply use pkgs.libheif. | ADOPT |
| [heic](https://github.com/imazen/heic) (imazen) | 0.2.1, 2026-12-09 | AGPL-3.0 OR commercial | Pure Rust, forbid(unsafe), grids/alpha/EXIF/ICC, fuzzed; 12 MP 48-tile ~135 ms on 4 threads. AGPL is a problem for a permissive CLI. | IGNORE (license) |
| [heic-decoder](https://github.com/Multipad-cyber/heic-decoder-rust) | 0.1.1, 2026-10-20 | MIT OR Apache-2.0 | Pure Rust, no unsafe, 62/63 Nokia conformance files, iPhone grid photos; ~75 ms per 12 MP grid photo (M4, all cores). 3 stars, 2 months old (despite dl90 222k). | WATCH (pure-Rust fallback once it matures) |
| [rawler](https://github.com/dnglab/dnglab) (dnglab) | 0.8.0, 2026-08-30 | LGPL-2.1 | Pure Rust RAW decoding, broad camera support, embedded preview/thumbnail extraction (good enough for hashing). Used by czkawka. | ADOPT (if RAW in scope) |
| [rawloader](https://github.com/pedrocr/rawloader) | 0.37.2, 2026-08 | LGPL-2.1 | Older, less camera coverage than rawler. | IGNORE |
| [jxl-oxide](https://github.com/tirr-c/jxl-oxide) | 0.12.6, 2026-05 | MIT OR Apache-2.0 | Pure-Rust JPEG XL (newer phones/Lightroom exports). | WATCH |
| [zune-jpeg](https://github.com/etemesi254/zune-image) / [turbojpeg](https://github.com/honzasp/rust-turbojpeg) | 0.5.19 / 1.6.0, 2026-12 | MIT etc. | image 0.25 already uses zune-jpeg. turbojpeg can decode at 1/8 scale (DCT scaling), ~5-10x faster for hashing a 12 MP JPEG; consider only if decode is the bottleneck. | WATCH |
| [kamadak-exif](https://github.com/kamadak/exif-rs) / [nom-exif](https://github.com/mindeng/nom-exif) | 0.6.2 (2026-11) / 3.8.2 (2026-12) | BSD-2 / see repo | EXIF orientation (apply before hashing!), capture time, GPS; nom-exif also reads HEIC/MOV/MP4 metadata (video duration/creation time for prefilters). | ADOPT one (nom-exif covers video too) |

`image` itself: 0.25.10 (2026-03-10), still the latest; no 0.26 yet, so image_hasher 4.x's `<0.26` bound is fine.

### 8. Tier summary and cost

- Pragmatic tier (pHash/dHash): ~1 KB code path, 8-32 bytes per image, hash time << 1 ms; cost is decode (JPEG 12 MP ~30-80 ms full-size, HEIC ~50-130 ms). Catches resize/re-encode/recompress/metadata-strip copies, the dominant cross-cloud case. Misses crops, rotations (unless you hash orientation-normalized pixels or use dihedral PDQ), and edits.
- Advanced tier (embeddings): 50-400 MB model, 2-40 ms/image CPU on top of decode (est.), 1-3 KB per image, needs an ANN or brute-force cosine pass and threshold tuning per model. Catches crops, light edits, filters, burst/near-identical shots, and enables semantic search. False positives on "same scene, different photo" are the main risk for a DEDUP tool, so embeddings should propose groups, never auto-delete.

### Implications for wupdedup

1. Bump `image_hasher` 2.0 -> 4.x (it is unused today) and implement a pHash/dHash stage for images after Blake3: hash orientation-normalized pixels, store hash in redb, pin hash algorithm/size/resize features as part of the stored schema version.
2. Add HEIC via `libheif-rs` 3.x `integration::image` hook (Nix: pkgs.libheif) so phone photos flow through the same `image` path; RAW via `rawler` embedded previews only if RAW is in scope; track `heic-decoder` as a future pure-Rust replacement.
3. Match with bk-tree or bucketed brute-force Hamming; at personal scale no ANN is needed, and near-dups should be reported as "review" groups, never auto-deleted like exact Blake3 matches.
4. Videos: metadata prefilter (duration, creation time via nom-exif) plus ffmpeg-sidecar keyframe hashes with image_hasher; evaluate `similario_core` before writing more than that.
5. Embeddings (fastembed-rs/ort or candle with MobileCLIP/DINOv2, usearch index) are a phase-2 opt-in feature behind a cargo feature flag; only worth it for crops/edits/bursts, at the cost of 50-400 MB models and minutes-to-an-hour of CPU per 100k photos.

---

## Area 5: Embedded storage, indexing and hashing (state as of 2026-12-28)

Context: wupdedup today pins `redb = "2.2"`, `blake3 = "1.5"`, `fastcdc = "3.1"`. `src/db/mod.rs` (607 lines) stores per-bucket `TableDefinition<&str, &[u8]>` (path -> serialized record) plus three hand-maintained secondary index tables `idx_hash`, `idx_size`, `idx_type` (all `&str -> &str`). Duplicate detection is a full scan in Rust (`find_duplicates`). No xxh3/gxhash pre-filter exists yet.

Version/date data comes from the crates.io API (queried 2026-12-28) and upstream changelogs. Licenses are crates.io metadata.

### Summary table

| Option | Latest stable (date) | License | Verdict |
|---|---|---|---|
| redb | 5.0.1 (2026-12-02) | MIT OR Apache-2.0 | WATCH (stay, but plan the upgrade or move) |
| SQLite via rusqlite | 0.44.0 (2026-12-10) | MIT | ADOPT (as the index store) |
| fjall | 3.1.13 (2026-10-25) | MIT OR Apache-2.0 | IGNORE |
| sled | 0.34.7 (2021 line; 1.0.0-alpha.124 2024-10-11) | MIT OR Apache-2.0 | IGNORE |
| Turso (ex-Limbo) | 0.8.4 (2026-12-14), 0.9.0-pre.10 | MIT | WATCH |
| DuckDB (duckdb-rs) | 1.20001.0 = DuckDB 2.0.1 LTS (2026-11-20) | MIT | ADOPT (analytics layer, optional) |
| Polars | 0.55.2 (2026-08-06) | MIT | IGNORE |
| native_db | 0.8.2 (2025-07-08) | MIT | IGNORE |
| fastcdc | 5.0.0 (2026-08-22) | MIT | WATCH (keep out of the hot path) |
| blake3 | 1.8.9 (2026-12-01) | CC0 / Apache-2.0 | ADOPT (bump) |
| xxhash-rust (xxh3) | 0.8.21 (2026-11-15) | BSL-1.0 | ADOPT (partial-hash pre-filter) |
| gxhash | 5.0.0 (2026-12-20) | MIT | IGNORE (for persisted hashes) |
| rapidhash | 4.5.1 (2026-09-17) | MIT OR Apache-2.0 | WATCH |

### Storage engines

#### redb
- Link: https://github.com/cberner/redb (changelog: https://github.com/cberner/redb/blob/master/CHANGELOG.md)
- Latest: 5.0.1 (2026-12-02); 5.0.2 unreleased. Very active (one author, Christopher Berner, plus contributors); ~9M recent downloads.
- Release cadence since wupdedup's pin: 2.3-2.6.x (2.6.4 on 2026-10-02 is a maintenance release of the 2.x line), 3.0.0 (2025-08-09), 3.1.x, 4.0.0 (2026-04-02) through 4.6.0, 5.0.0 (2026-11-18). That is three major versions past 2.x in ~16 months.
- Migration path, which has to go one step at a time:
  - 2.x -> 3.x: file format v2 -> v3. Since 2.6.0 redb can write v3 (`Builder::create_with_file_format_v3()`), and you migrate with `Database::upgrade()`, **which exists only in redb 2.6**. 3.0 cannot open v2 files. 3.0 also changed the encoding of variable-width tuples (arity > 1); old data needs the `Legacy<T>` wrapper. API breaks: `begin_read()`/`cache_stats()` moved to the `ReadableDatabase` trait, `Durability::Paranoid` removed, `set_durability()` returns `Result`.
  - 3.x -> 4.x: `Legacy` removed, so any legacy tuple data has to be rewritten while still on 3.x. 4.4 changed the `Option<T>` encoding for niche types.
  - 4.x -> 5.x: `Option<&str|String|bool|char>` encoding changed (`TableTypeMismatch` unless wrapped in `Legacy<T>`); inherent `get()`/`range()` on read-only tables removed (use traits); `Range` borrows the table; `compact()` takes `CompactionMode`; file locking switched to byte-range locks, and the changelog warns "On Linux, do not use redb 4.2 or earlier on a database that redb 5.x has open". Upstream's recommended migration pattern: create a new table and copy the data across.
- Impact on wupdedup: the schema is only `&str -> &[u8]` and `&str -> &str` (no tuples, no `Option`), so the type-encoding breaks barely apply. The real cost is the file format: an existing 2.2 DB has to be opened with 2.6 and `upgrade()`d, or (simpler, and in practice the only sane choice for a re-derivable index) **dropped and rebuilt by re-scanning**. Code changes are small (trait imports, `ReadableDatabase`), roughly half a day. Risk is low if the DB is treated as a cache that can be rebuilt. Without a schema/format version stamp, though, users will hit opaque open errors.
- Fit: fast and simple, ACID, pure Rust. But it is a KV store, so every query ("dupes by size then hash", "folder similarity") is hand-written index maintenance and scanning, there is no ad-hoc inspection tool, and the major-version churn is high.
- Verdict: **WATCH**. If you stay on redb, jump straight to 5.x with a rebuild-on-mismatch policy. Do not invest further in hand-rolled secondary indexes.

#### SQLite via rusqlite
- Link: https://github.com/rusqlite/rusqlite
- Latest: 0.44.0 (2026-12-10), `bundled` feature ships current SQLite 3.x. ~96M recent downloads, very active, MIT (SQLite itself is public domain).
- Fit: very strong. The data is relational (files, folders, sources, hashes), and SQL indexes replace the three manual index tables (`CREATE INDEX ON files(size)`, `(hash)`, `(type)`). Duplicate grouping becomes `GROUP BY size HAVING count>1`, then hash. The file format has been stable for 20+ years, and any `sqlite3` CLI or GUI can inspect it, which beats redb for debugging and ad-hoc questions. WAL mode handles one writer plus concurrent readers, which is enough for a single-process indexer. DuckDB can attach the SQLite file directly for heavy analytics. Costs: a C dependency (bundled build, fine under Nix), and you need batching (transactions of ~10k rows) for scan throughput.
- Verdict: **ADOPT** as the index store, replacing redb for the metadata index.

#### fjall
- Link: https://github.com/fjall-rs/fjall (3.0 announcement 2026-01-02: https://fjall-rs.github.io/post/fjall-3/)
- Latest: 3.1.13 (2026-10-25), active, MIT OR Apache-2.0, MSRV 1.91.
- Fit: an LSM KV store tuned for write-heavy, large datasets, with keyspaces and optional transactions. Same queryability problem as redb, and more tuning surface. wupdedup's workload is read-mostly with modest size (millions of rows at most).
- Verdict: **IGNORE**. It is a good engine for the wrong problem; it does not fix the "no SQL" gap.

#### sled
- Link: https://github.com/spacejam/sled
- Latest stable 0.34.7; the 1.0 line is still alpha (1.0.0-alpha.124, 2024-10-11), with no release in over two years.
- Verdict: **IGNORE**. Effectively stalled; the format is not stable.

#### Turso (formerly Limbo; Rust SQLite rewrite)
- Link: https://github.com/tursodatabase/turso , https://turso.tech/what-is-turso
- Latest: `turso` 0.8.4 (2026-12-14), 0.9.0-pre.10 in flight; the `limbo` crate is dead (0.0.22, 2025-06). MIT. Turso has been part of Supabase since Oct 2026. Turso's site now says the embedded database is "production ready" (features not marked beta/experimental), but most third-party write-ups from mid to late 2026 still call it beta, and it is pre-1.0 with weekly pre-releases.
- Fit: attractive later, because it is pure Rust (no C toolchain), async I/O, MVCC concurrent writes, and SQLite file compatibility, so a rusqlite-built DB could later be opened by Turso. Today the API is pre-1.0 and SQL coverage is incomplete.
- Verdict: **WATCH**. Build on rusqlite now; reassess when Turso reaches 1.0. File compatibility keeps that migration cheap.

#### DuckDB (duckdb-rs)
- Link: https://github.com/duckdb/duckdb-rs ; DuckDB 2.0.1 LTS announcement https://duckdb.org/2026/11/20/announcing-duckdb-201 (2.0.0 LTS 2026-10-21, supported to at least Oct 2027)
- Latest crate: 1.20001.0 (2026-11-20), which by the crate's 1.MMmmpp versioning means DuckDB 2.0.1. MIT. Active.
- Fit: the right engine for the analytics question "which folders are 90% duplicates of each other". That is a self-join of folder -> hash sets (Jaccard containment via `GROUP BY folder_a, folder_b` over shared hashes), which a columnar engine runs in seconds on millions of rows and an OLTP store or KV scan does not. DuckDB can `ATTACH 'index.sqlite' (TYPE sqlite)` or read Parquet exports, so it does not have to be the primary store. Costs: a large C++ dependency (bundled build adds a lot of compile time and binary size; the 2.0 C API rework may lag in bindings), and its single-writer file model is not ideal as the live index.
- Verdict: **ADOPT** as an optional analytics layer (a feature flag, or a `wupdedup report` subcommand), not as the primary store.

#### Polars
- Link: https://github.com/pola-rs/polars
- Latest Rust crate: 0.55.2 (2026-08-06). MIT. The Rust API is still pre-1.0 and churns, with heavy compile times; the project's focus is the Python API.
- Verdict: **IGNORE**. DuckDB SQL covers the same analytics with less API churn.

#### native_db
- Link: https://github.com/vincent-herlemont/native_db
- Latest: 0.8.2 (2025-07-08), no release in ~18 months. MIT. It is an ORM-like layer with derive-based secondary indexes and model migration **on top of redb**, so it inherits redb's format churn and lags upstream redb majors.
- Verdict: **IGNORE**. It would solve hand-written indexes but couples you to a stale wrapper over a fast-moving engine.

### Chunking and hashing

#### fastcdc (content-defined chunking)
- Link: https://github.com/nlfiedler/fastcdc-rs (changelog in repo)
- Latest: 5.0.0 (2026-08-22). The 3.x -> 5.x changes: 3.2 added a seeded gear table for `v2020`; 4.0 (2026-04) moved sizes to `usize`, size checks became `debug_assert!`, and 4.0.1 restored the 3.x mask rounding (4.0.0 had silently changed cut points); 5.0 makes `v2020` require even min/avg/max sizes, fixes a stale hash on a trailing odd-length chunk, adds `rechunk()`, and is 7-14% faster (an unreleased unroll claims 30-60% on x86_64). `v2020` is the module receiving active work; `ronomon` and `v2016` remain for compatibility. MIT.
- Caveat: chunk boundaries changed between 4.0.0 and 4.0.1, and the trailing-chunk hash between 4.x and 5.0, so any persisted chunk hashes must be tagged with the crate version and parameters.
- Is CDC worth it for wupdedup? Mostly **no**. The corpus is photos and videos (SmugMug plus local) in already-compressed formats (JPEG/HEIC/MP4). Duplicates there are exact copies (whole-file hash) or re-encodes/resizes (perceptual hash, which `image_hasher` already covers). Shared byte ranges between distinct media files are rare, and edited JPEGs re-encode the whole entropy stream. CDC also cannot be applied to SmugMug-side files without downloading them (the API exposes MD5 and size, not chunks). CDC pays off for backup-style storage dedup (VM images, archives, documents with insertions), which is not the stated goal, and it multiplies index rows by ~100-1000x per file.
- Verdict: **WATCH**. Keep the dependency optional or behind a feature flag, use `v2020` if you ever enable it, and do not build the index schema around chunks. If kept, bump to 5.x and make the sizes even.

#### blake3
- Link: https://github.com/BLAKE3-team/BLAKE3
- Latest: 1.8.9 (2026-12-01), very active, CC0-1.0 OR Apache-2.0. The 1.x output is stable, so this is a no-risk bump from 1.5. Use the `mmap` + `rayon` features (`Hasher::update_mmap_rayon`) to hash large videos multi-threaded at memory bandwidth. Keep it as the authoritative full-content hash.
- Verdict: **ADOPT** (bump to 1.8 and enable mmap/rayon).

#### xxh3 (xxhash-rust) and twox-hash
- Links: https://github.com/DoumanAsh/xxhash-rust (0.8.21, 2026-11-15, BSL-1.0), https://github.com/shepmaster/twox-hash (2.1.5, 2026-10-04, MIT)
- Fit: the output is a frozen, portable specification, so it is safe to persist. Use it for the middle stage of the size -> partial hash -> full hash pipeline: hash the first and last 64 KiB (plus the size) of files that share a size, and BLAKE3 only the files whose partial hashes collide. On large media sets this skips full reads for most size collisions. Pick one crate; twox-hash avoids the less common BSL license, while xxhash-rust is slightly faster with a smaller dependency.
- Verdict: **ADOPT** (either crate; persist as `partial_xxh3_128` with the window size recorded).

#### gxhash
- Link: https://github.com/ogxd/gxhash
- Latest: 5.0.0 (2026-12-20). MIT. The fastest in-memory hash, but it needs AES-NI+SSE2 or ARM AES+NEON and fails to build without them (no RISC-V/wasm, no software fallback, wants `-C target-cpu=native` or `+aes,+sse2`). Output can change between major versions (v4 vs v5), and the default build hasher is randomly seeded.
- Verdict: **IGNORE** for anything persisted. It is acceptable only as an in-process `HashMap` hasher, and even there the gain is negligible next to disk I/O.

#### rapidhash
- Link: https://github.com/hoxxep/rapidhash (4.5.1, 2026-09-17, MIT OR Apache-2.0)
- A portable, fast, no-hardware-requirement alternative to xxh3, but its persistent-output stability story is younger.
- Verdict: **WATCH**. xxh3 is the safer persisted format.

### Key questions answered
1. **Is redb still the right store versus SQLite?** No. wupdedup's value is in queries (duplicate groups, folder overlap, per-source stats), and SQLite gives indexes, ad-hoc SQL, a stable file format, and universal tooling for free. redb's speed edge does not matter next to disk/network I/O. redb only wins on "pure Rust, no C"; Turso may cover that later with SQLite file compatibility.
2. **What do the cost and risk of redb 2 -> 3 (now -> 5) look like?** Code changes are small for this simple schema (string and byte values, no tuples or Options). The file format forces either a stop at 2.6 to call `Database::upgrade()` or a rebuild. Three majors in 16 months means the churn will recur. If you stay, go straight to 5.x and rebuild the index on a format mismatch.
3. **Is CDC worth it?** Not for a photo/video dedup index. Use whole-file BLAKE3 for exact duplicates, perceptual hashing for near-duplicates, and an xxh3 partial hash as a cheap pre-filter. Reserve CDC for a possible future "storage savings across versions" feature.

### Implications for wupdedup
1. Replace `src/db/mod.rs` (redb, plus three manual index tables) with a rusqlite schema (`sources`, `folders`, `files(size, partial_xxh3, blake3, mime, path)` with SQL indexes), and treat the DB as a rebuildable cache with a `schema_version` pragma.
2. If you defer that, skip 3.x/4.x and go straight to redb 5.x with "rebuild on open failure"; do not attempt the 2.6 `upgrade()` dance for a re-derivable index.
3. Add a three-stage dedup pipeline: group by size, then a persisted xxh3-128 over the head and tail windows, then BLAKE3 (bump to 1.8, `update_mmap_rayon`) only on collisions. For SmugMug, pre-group with its API size plus MD5 before downloading.
4. Answer folder-overlap questions with DuckDB 2.0 attaching the SQLite file, behind an optional feature or subcommand, rather than hand-written Rust scans.
5. Demote fastcdc to an optional feature (bump to 5.x `v2020`, even sizes, version-tagged chunk records) or drop it; watch Turso 1.0 as a pure-Rust drop-in for the SQLite file.

### Sources
- https://github.com/cberner/redb/blob/master/CHANGELOG.md
- https://crates.io/api/v1/crates/{redb,fjall,sled,rusqlite,turso,limbo,duckdb,polars,native_db,fastcdc,blake3,xxhash-rust,twox-hash,gxhash,rapidhash}
- https://github.com/nlfiedler/fastcdc-rs/blob/master/CHANGELOG.md
- https://fjall-rs.github.io/post/fjall-3/ , https://www.phoronix.com/news/Fjall-3.0-Released
- https://turso.tech/what-is-turso , https://flaviocopes.com/libsql-turso/ , https://ghtrends.dev/tursodatabase/turso/
- https://duckdb.org/2026/10/21/announcing-duckdb-200 , https://duckdb.org/2026/11/20/announcing-duckdb-201
- https://github.com/ogxd/gxhash

---

## Area 6: Adjacent / superseding projects for wupdedup (as of 2026-12-28)

Baseline: the Jan 2023 README survey (origin/main) listed MultCloud, CloudMounter, mist, ManageIQ, Unifi Drive, enterprise storage vendors, a long list of local image/video dedup tools, and rclone (rejected for "no recursive listing on many providers, no metadata-only hash fetch, rclone config lock-in, bloat"). This survey revisits the space in late 2026.

Caveat: dates and versions below come from web search summaries and project pages fetched on 2026-12-28. Spacedrive was checked directly on GitHub; the rest are aggregated from release pages, forums and reviews.

### Two facts that reshape the problem since 2023

1. **Google Photos is closed to third-party readers.** Since 2025-03-31 the Google Photos Library API only lets an app list and read media that the same app uploaded. rclone's `googlephotos` backend is deprecated (tier 5, issue "plan to remove" #8434). The only complete export is Google Takeout (zips plus JSON sidecars), or the Picker API (the user picks items by hand). So no tool, wupdedup included, can coalesce Google Photos live. It has to be an offline Takeout ingest. Sources: [rclone #8434](https://github.com/rclone/rclone/issues/8434), [rclone forum](https://forum.rclone.org/t/google-photos-no-longer-allowing-rclone-access-to-all-photos-any-workarounds-why-not-add-this-feature-to-gphotosdl/54310), [TrueNAS docs](https://www.truenas.com/docs/scale/25.10/scaletutorials/dataprotection/cloudsynctasks/addgooglephotoscloudsynctask/).
2. **Each cloud hashes differently, and rclone already exposes those hashes.** Drive returns MD5/SHA1/SHA256, OneDrive QuickXorHash, Dropbox content_hash, S3 an ETag (MD5 only for non-multipart uploads). `rclone lsjson --hash` / `rclone hashsum` fetch them without downloading, and the `hasher` backend caches hashes. That answers the README's 2023 objection "rclone can't fetch metadata-only". Comparing files across clouds still needs one common hash (Blake3), and getting it means downloading each file once. Where wupdedup still adds value is the cross-provider hash join and caching it.

### Projects

#### rclone (core) + rclone UI
- Links: https://rclone.org , https://github.com/rclone/rclone-ui , https://rcloneui.com
- Status: rclone 1.76.0 (2026-11-06), 1.76.1 (2026-12-09). Rclone UI is now under the official `rclone` GitHub org: v4.0.0 stable, v4.0.1-beta.2 (2026-12-26). It is a Tauri desktop app that drives `rclone rcd`.
- Maintenance: very active. License: MIT (rclone), Apache-2.0 (rclone-ui).
- Overlap: transport for 70+ backends, server-side copy/move, `dedupe` (only within one remote, by name and hash), `check` / `cryptcheck`, and `lsjson --hash`. It does NOT do cross-remote content dedup, a global index, or "one canonical copy" planning. It has no SmugMug backend (FRs [#2267](https://github.com/rclone/rclone/issues/2267), [#6495](https://github.com/rclone/rclone/issues/6495); a "smugmug: add backend" PR may be pending, unconfirmed). Google Photos read access is dead (see above).
- Verdict: **ADOPT** as the transport and listing layer (via `librclone` / the rc API, or by emitting rclone commands). Don't rebuild per-cloud clients except where rclone has none (SmugMug).

#### MultCloud
- Link: https://www.multcloud.com
- Status: active SaaS in 2026 with 30-40+ clouds, cloud-to-cloud transfer/sync, scheduling and email migration. Free tier, premium plans.
- License: proprietary SaaS. Transfers run on their servers, so you hand OAuth tokens to a third party.
- Overlap: moves data between clouds. Duplicates are handled only as skip/rename/overwrite during a transfer. No content-hash index and no dedup across your whole collection. ([Cloudwards review 2026](https://www.cloudwards.net/multcloud-review/))
- Verdict: **IGNORE**. Closed, trust-heavy, and no dedup.

#### odrive
- Link: https://www.odrive.com
- Status: releases continue (Win v.8018 / Mac v.8017, 2026-11-05), but **the free consumer tier was discontinued on 2026-03-31** and the product now focuses on business and enterprise. ([release notes](https://forum.odrive.com/t/desktop-and-web-releases-11-05-2026-win-v-8018-mac-v-8017/10649))
- License: proprietary.
- Overlap: a unified multi-cloud folder view with placeholder sync. No dedup.
- Verdict: **IGNORE**. It is leaving the personal market.

#### Air Explorer / Air Cloud Analyzer
- Links: https://www.airexplorer.net , https://www.aircloudtools.com
- Status: active. Air Explorer Pro adds unlimited accounts, scheduling, CLI and "AI control". The separate **Air Cloud Analyzer** has a "Duplicated Files" view across connected cloud accounts.
- License: proprietary, Windows/macOS only.
- Overlap: the closest commercial match to wupdedup's "find duplicates across clouds". It matches by provider hashes where they are compatible, so cross-provider matching is limited. It's a GUI, has no open index, and is not scriptable for Linux/NAS.
- Verdict: **WATCH** as the commercial benchmark for UX, not as something to adopt.

#### CloudMounter
- Link: https://cloudmounter.net
- Status: active (Mac 4.19, 2026-11-26; Win 3.10, 2026-12-10). $29.99 one-time.
- License: proprietary.
- Overlap: mounts clouds as drives. A local dedup tool such as czkawka could then scan the mounts, but every file would be read over the network. No built-in dedup.
- Verdict: **IGNORE**. `rclone mount` does the same thing, openly.

#### git-annex
- Link: https://git-annex.branchable.com
- Status: 10.20261026 (2026-10-26, security release CVE-2026-112818 adding `verifyremote`). rclone has a built-in `rclone gitannex` special remote, tightened in 1.76.1.
- Maintenance: very active (Joey Hess). License: AGPL-3.0 (most of it GPL).
- Overlap: high on the "coalesced store" side. Content-addressed keys (SHA256E, BLAKE2 and others), location tracking for every key across many remotes (`whereis`), `numcopies` policy, `dropunused`, special remotes for any rclone backend, `importtree` / `export` for cloud trees. Duplicate content maps to the same key, so dedup comes free once files are imported. Gaps: it has to download content to key it (the same cost as wupdedup), steep learning curve, no SmugMug or Google Photos ingest, no photo-aware logic (EXIF, near-duplicates).
- Verdict: **ADOPT as a target format**. A git-annex repo is a natural end state for the "coalesced, deduplicated whole", and the most credible pivot is for wupdedup to emit git-annex operations.

#### DataLad
- Link: https://www.datalad.org
- Status: 1.9.0 (2026-12-27), monthly releases. License: MIT.
- Overlap: a git-annex front end aimed at research data (provenance, nested datasets). It adds nothing for personal-media dedup beyond what git-annex has.
- Verdict: **IGNORE** (use git-annex directly). Possibly WATCH for its Python API if the plan ever scripts git-annex.

#### Perkeep
- Link: https://perkeep.org
- Status: v0.12 "Toronto" (2025-11-11), the first release in 5 years. Commits continue (about 44 since then); a "renewed development" thread is on the mailing list. License: Apache-2.0.
- Overlap: philosophically the closest. It is a content-addressed personal archive with importers (historically Flickr, Picasa, Twitter and others; most importers are stale) and blob storage on S3/GCS/local. Gaps: small community, broken or old importers, no Google Photos / SmugMug / OneDrive ingest, and blobs aren't plain files.
- Verdict: **WATCH**. Good ideas (permanodes, claims) but not a practical hub.

#### Immich
- Link: https://immich.app , https://github.com/immich-app/immich
- Status: v3.0.0 (2026-07-01, the first major bump), 3.0.x patches. Added Workflows (preview) and integrity checks (untracked / missing / checksum mismatch). License: AGPL-3.0. Very active, ~90k+ stars.
- Overlap: a strong destination for photos and videos. It dedups by checksum at upload and has a duplicates review UI (since v2.7 the server suggests which copy to keep and merges album/tag/rating metadata), plus CLIP-based similar detection. Gaps: **external libraries are not content-hashed** (the hash is of the path), so there is no dedup across external libraries or between external and uploaded ([#23898](https://github.com/immich-app/immich/issues/23898), [discussion #25577](https://github.com/immich-app/immich/discussions/25577)). Photos and videos only, no documents. No cloud pull (ingest goes through `immich-go` for Takeout or the CLI).
- Verdict: **ADOPT as a photo/video destination**. wupdedup's job is to give it a deduplicated, canonical upload set (the dedup Immich won't do for external libraries).

#### PhotoStructure
- Link: https://photostructure.com
- Status: very active in 2026. v2026.12.3 (2026-12-04) added authentication; v2026.9 brought Apple Photos albums and people; a desktop app since v2026.4. License: proprietary freemium (Node edition source-available-ish, but not FOSS).
- Overlap: the best existing "point it at many local/NAS folders and get a deduplicated library" engine. It does fuzzy and exact dedup, picks the best variant, and can copy into an organized library. Gaps: local filesystems only (clouds have to be mounted or synced first), photos and videos only, closed.
- Verdict: **WATCH**. Its dedup heuristics (variant selection) are worth studying, and it suits users who just want photos done.

#### digiKam
- Link: https://www.digikam.org
- Status: 9.0.0 (2026-03-08, Qt6), 9.1.0 (2026-06-07), 9.2.0 (2026-10-29, natural-language LLM search, MariaDB). 9.3 is planned for 2027-03. License: GPL-2.0+.
- Overlap: local photo management with a fuzzy-duplicate finder (Haar fingerprint). No clouds and no cross-device index.
- Verdict: **IGNORE** for coalescing. It's a curation tool to use after coalescing.

#### Ente Photos
- Link: https://ente.io , https://github.com/ente-io/ente
- Status: photos-v1.3.70 (2026-11-13). AGPL-3.0, self-hostable, end-to-end encrypted.
- Overlap: destination with a solid **Google Takeout importer** (reads JSON sidecars, collapses album duplicates). Exact dedup in-app by hash plus "remove similar images". Gaps: encrypted on the client, so no server-side index for outside tools. Photos only. Compressed "storage saver" copies don't match the originals.
- Verdict: **WATCH** as an alternative destination to Immich. Its Takeout handling is a reference for wupdedup's Takeout ingest.

#### Spacedrive
- Link: https://github.com/spacedriveapp/spacedrive , https://v2.spacedrive.com
- Status: v1 development was **paused 2025-03** (out of funding, v0.4.3). A ground-up **v2 rewrite** started 2025-06; v2.0.0-alpha.1 came out 2025-12-26, and the README now says "2.0 Beta planned for 2026-12-05" (nightly builds only, no tagged releases listed). **Relicensed from AGPL-3.0 to Apache-2.0 on 2026-03-24.** One unconfirmed user comment (Oct 2026) claims it is being discontinued. The repo shows no such notice.
- Overlap: **the most direct conceptual overlap of anything surveyed.** It is Rust and uses **BLAKE3 content identities** that link the same bytes across sources and devices, sampled hashes plus full-byte confirmation before cleanup, cloud sources via OpenDAL (S3, Drive, OneDrive, Dropbox, Azure, GCS), a CLI and daemon, and P2P sync between devices. Gaps: pre-beta, funding history is fragile, Windows lags, no headless server edition yet, no SmugMug or Google Photos. It's unclear whether cloud files are fully content-hashed or only sampled.
- Verdict: **WATCH closely**. If v2 reaches a stable beta with a usable headless CLI, it covers most of wupdedup's scan-hash-index core. wupdedup could even share a hash format (both use Blake3; check that the sampling scheme matches).

#### Syncthing
- Link: https://syncthing.net
- Status: 2.0.0 (2025-08-12, LevelDB to SQLite), 2.0.x through 2026. MPL-2.0. Active.
- Overlap: P2P sync between your own devices, with block-level hashes (SHA256) internally. No clouds, no dedup across folders.
- Verdict: **IGNORE** for coalescing. It may move the final library between devices.

#### Kopia / restic / Borg as a "coalesced store"
- Links: https://kopia.io , https://restic.net , https://www.borgbackup.org
- Status: restic 0.19.1 (2026-07), Kopia 0.23.1 (2026-06), Borg 1.4.5 (2026-07), Borg 2.0 still beta (b25). All active. Licenses: Apache-2.0 (Kopia), BSD-2 (restic, Borg).
- Overlap: back up every source into one repo (restic/Kopia over rclone or S3) and you get content-defined-chunk dedup for free, including across sources. That is the cheapest way to coalesce bytes. Gaps: the result is an opaque snapshot store, not an organized browsable collection. It tells you nothing about which file is canonical, can't clean up sources, and repos never dedup against each other.
- Verdict: **ADOPT as the safety net** (snapshot every source before any destructive dedup action). It is NOT a replacement for organization.

#### AI-agent approaches (LLM driving rclone)
- Links: https://github.com/rclone-ui/rclone-mcp (npm `rclone-mcp`, published 2026-02, 98 rc endpoints, `--read-only` mode), https://glama.ai/mcp/servers/angenge/rclone-mcp-server (MIT, updated 2026-11)
- Status: community MCP servers. AgentSeal scored rclone-mcp 45/100 "risky" (2026-03). Air Explorer Pro advertises "AI control".
- Overlap: an agent (Claude Code etc.) can already list remotes, pull hashes and run copies. That works for one-off migrations, but it has no durable index, duplicate decisions can't be reproduced, a large collection costs a lot of context, and letting an agent run delete/sync is dangerous.
- Verdict: **WATCH, and design for it**. The strongest pattern is "deterministic index + plan file, LLM reviews and explains the plan, a human approves, the tool executes". wupdedup could expose its index and plan through an MCP or JSON interface rather than compete with agents.

#### Mentioned for completeness
- czkawka / krokiet (https://github.com/qarmin/czkawka): a local-only duplicate and similar-image finder, still the best FOSS local dedup. **ADOPT as an optional near-duplicate pass** on the local cache, not as a competitor.
- immich-go (https://github.com/simulot/immich-go): Takeout to Immich uploader. **ADOPT** as the last step for the photo destination.

### Summary table

| Project | Cross-cloud | Content dedup | Open | Maint. | Verdict |
|---|---|---|---|---|---|
| rclone + rclone UI | yes (no SmugMug, GPhotos dead) | within remote only | MIT/Apache | very active | ADOPT (transport) |
| git-annex | yes (via rclone) | yes (keys) | AGPL/GPL | very active | ADOPT (target format) |
| Immich | no (ingest only) | upload-only, not external libs | AGPL | very active | ADOPT (photo dest) |
| restic/Kopia | yes (via rclone) | chunk-level, opaque | BSD/Apache | active | ADOPT (safety net) |
| Spacedrive v2 | yes (OpenDAL) | yes, BLAKE3 | Apache-2.0 | pre-beta, fragile | WATCH closely |
| PhotoStructure | no (local) | yes, photo-aware | proprietary | active | WATCH |
| Ente | no (Takeout import) | exact + similar | AGPL | active | WATCH |
| Air Cloud Analyzer | yes | provider hashes | proprietary | active | WATCH |
| Perkeep | weak | yes (blobs) | Apache | revived, slow | WATCH |
| rclone MCP / agents | yes | no | MIT | new | WATCH, design for it |
| MultCloud, odrive, CloudMounter | yes | no | proprietary | active | IGNORE |
| DataLad, digiKam, Syncthing | n/a | partial / no | FOSS | active | IGNORE |

### Niche + pivot options for wupdedup

1. Remaining niche: nothing open does a **global, cross-provider content index** (one Blake3 per file across SmugMug + Drive + OneDrive + Dropbox + NAS + Takeout) with **reproducible "canonical copy" decisions**. rclone dedups within one remote, Immich skips external libs, git-annex needs a full import first, and Spacedrive is pre-beta.
2. Unique ingest value: SmugMug (rclone has no backend) and Google Takeout (the only route out of Google Photos since 2025-03-31). Keep those two as first-class sources and delegate everything else to rclone (`lsjson --hash` + `cat` / `librclone`) instead of writing per-cloud clients.
3. Recommended pivot: **become a planner, not an actor**. `scan -> hash -> index -> plan` emits a reviewable, deterministic plan (JSON plus an rclone script, and/or git-annex `addurl` / `importtree` / `drop` commands, and/or an immich-go upload list). Execution stays with battle-tested tools, guarded by a restic/Kopia snapshot first.
4. Agent-friendly surface: expose the redb index and plan through a JSON/MCP interface so an LLM can query "where are all copies of X" and explain the plan, while deletes still need explicit human approval.
5. Watch trigger: if Spacedrive v2 ships a stable headless CLI with full-content BLAKE3 for cloud sources, re-evaluate. wupdedup could shrink to a SmugMug/Takeout importer plus planner on top of it (or of git-annex) rather than keep its own indexer.
