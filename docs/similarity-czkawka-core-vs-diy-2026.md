# Similar-image finder: depend on `czkawka_core` or build our own? (2026-12-29)

Decision input for [D5](direction-decision-2026.md#d5-perceptual-or-embedding-similarity-now-or-later) and question 1 of [similarity-options-2026.md §9](similarity-options-2026.md#9-open-questions-recommendation-first). That doc recommended building the finder inside wupdedup; the owner leans toward depending on `czkawka_core`, which fits the standing policy "favor mature, active open source over DIY; fork and upstream early and often". This doc re-checks the question from source, without assuming the earlier answer.

Evidence base: `~/src/czkawka` at `76b4c3e` (2026-12-28, master, unreleased 13.0; workspace still says `czkawka_core` 12.0.2), `~/src/img_hash` (the `image_hasher` crate) at `6d71772` (2026-12-22), `cargo tree`/`cargo metadata` run against czkawka's own `Cargo.lock`, crates.io API and `gh` (read-only) on 2026-12-29. Line numbers refer to those commits. Judgements are marked **(judgement)**; anything not checked is marked **(unverified)**.

Glossary:

- **czkawka**: a popular duplicate/similar-file finder (36.8k GitHub stars) by Rafał Mikrut (`qarmin`). `czkawka_core` is its scanning engine; `czkawka_cli`, Krokiet and Cedinia are front ends on top of it.
- **image_hasher**: the perceptual-hash crate czkawka uses underneath. Same maintainer. It turns pixels into a short fingerprint; it does not search or group.
- **Perceptual hash / Hamming distance**: a 64-256 bit fingerprint of how an image looks; two fingerprints are compared by counting differing bits.
- **pHash**: "mean hash after a DCT" (DCT = discrete cosine transform, the maths JPEG uses). In image_hasher it is `HashAlg::Mean` plus `preproc_dct()`. The owner already chose 64-bit pHash for stage 1.
- **BK-tree**: an in-memory tree that answers "which hashes are within distance N of this one" without comparing against every hash.
- **Union-find**: a small algorithm that merges overlapping pairs ("A~B", "B~C") into groups ("A, B, C").
- **MSRV**: minimum supported Rust version a crate needs to compile.
- **rclone source**: wupdedup's planned source type where a file lives in a cloud remote and its bytes arrive through `rclone cat` as a stream, with no local path.

---

## 1. The problem in plain language

Finding near-duplicate photos has four layers. The question is only about who owns which layer:

```
similar-image finder
├─ 1 DECODE    file bytes ──► pixels, rotated upright (JPEG, HEIC, RAW preview)
├─ 2 HASH      pixels ──► 64-bit pHash                    (image_hasher does this)
├─ 3 STORE     hash ──► remembered so it is never recomputed
└─ 4 SEARCH + GROUP  "which hashes are within N bits?" ──► groups for review
```

`czkawka_core` bundles all four behind one call, but it bundles them for its own app: it walks local folders itself, reads files by path, keeps its own cache file, and hands back groups of paths. wupdedup already has (or is building) its own version of everything around those layers: a SQLite index keyed by content hash (BLAKE3), sources that may be cloud remotes, and a reviewable JSON plan.

What each option means in practice:

| | **A. Depend on `czkawka_core`** | **B. Own finder, copy czkawka's algorithm** | **Recommended: B on top of `image_hasher`** |
|---|---|---|---|
| What we add to `Cargo.toml` | `czkawka_core` (about 300 crates: audio codecs, archive and PDF readers, translations, trash, video tools) | `image_hasher` (22 crates) + a decoder | same as B |
| Who walks the files | czkawka walks local folders (or a list of local file paths we pass it) | our index / Source trait | our index / Source trait |
| Cloud files (rclone) | must first exist as local files (download to temp, or `rclone mount`); czkawka opens them by path | decode straight from the `rclone cat` byte stream | same as B |
| Where hashes live | czkawka's own cache file (`~/.cache/czkawka/...bin`, keyed by path + size + mtime), or nowhere if disabled | our SQLite table, keyed by BLAKE3, hashed once per content | same as B |
| Can it compute the owner's 64-bit pHash? | **no**: it never enables image_hasher's DCT step; its "Mean" is aHash, not pHash (needs a patch) | yes, one line (`preproc_dct()`) | yes |
| Do results include the hashes? | no (stripped before grouping) | yes | yes |
| Breaking upgrades | every release since 2023 is a new major (8 majors in 3.5 years); MSRV jumps with each (master needs Rust 1.99) | image_hasher: 3 majors in 2 years, each documented | same as B |
| Code we write | about 150 lines of adapter + temp-file plumbing, plus 4-7 upstream patches to make it fit | about 400-600 lines of production code + tests | same as B, and we upstream fixes to image_hasher |

Why the earlier doc picked B, in plain terms: czkawka's *algorithm* (thresholds, rotation hashing, BK-tree search, group merging) is good and MIT-licensed, but its *library* is the engine of a desktop app, so taking the library means taking the app's assumptions (local folders, its cache, its hash settings, its dependency list) and fighting them. Copying the few hundred lines that matter, with attribution, gets the algorithm without those assumptions. Section 3.5 checks that reasoning claim by claim: it mostly holds, two points were overstated or missed, and one strong argument was missing.

## 2. Recommendation (1-2 sentences)

**Option B, framed as "depend on the shared lower layer": depend on `image_hasher` (the mature, widely used crate that does the actual hashing, maintained by czkawka's author) and write only the thin wupdedup-specific search-and-group layer (about 400-600 lines), copying czkawka's grouping logic and vendored BK-tree with MIT attribution; apply "fork and upstream" to `image_hasher` (and to czkawka, for bugs we find in the copied logic), and keep `czkawka_cli` as an optional second opinion.** Do not depend on `czkawka_core` now; revisit if it ever gains Cargo features to drop the unrelated tools and an entry point that accepts precomputed hashes.

## 3. Why

### 3.1 The three strongest reasons

1. **`czkawka_core` cannot compute the hash the owner chose.** `collect_image_file_entry` builds its hasher from `hash_size`, `hash_alg` and `resize_filter` only (`czkawka_core/src/tools/similar_images/core.rs:217-220`); `rg preproc_dct` over the whole czkawka repo finds nothing. image_hasher documents `Mean` + `preproc_dct()` as "the classic pHash ... most robust against edits" (`img_hash/docs/BEST_PRACTICES.md:14`, `img_hash/src/lib.rs:240-256`). Using czkawka as-is means switching to its default (Gradient, 16x16 = 256 bits, Nearest filter: `czkawka_cli/src/commands.rs:406-425`) or to an aHash, i.e. reopening a decision the owner already made, or getting a parameter added upstream first.
2. **It is built around local paths and its own cache, which is the opposite of wupdedup's index-plus-rclone design.** The only public entry point is `Search::search(stop_flag, progress)` (`traits.rs:24-58`), which runs directory traversal (`core.rs:54-60`), decodes each file by path string (`core.rs:212`, `common/image.rs:123`), loads/saves a bincode cache keyed by path (`core.rs:115-148`, file name at `core.rs:982-995`), searches, and finally calls `delete_files` (`traits.rs:47`, a no-op with the default `DeleteMethod::None`, `common/tool_data.rs:68`). There is no public way to feed it image bytes, a list of precomputed hashes, or to get hashes back (`add_hashes_to_map` strips them, `core.rs:232-235`; `ImagesEntry.hashes` arrives empty). For a cloud file this means: download to a temp path, let czkawka decode and hash it, lose the hash, and do it again next run unless czkawka's path-keyed cache happens to hit (it will not, because temp paths change).
3. **The mature, reusable open-source part is `image_hasher`, not `czkawka_core`.** On crates.io `image_hasher` has 1.70M downloads (636k in the last 90 days) and is used widely; `czkawka_core` has 60k downloads and its only reverse dependencies are czkawka's own front ends (`czkawka_cli`, `czkawka_gui`, `krokiet`, plus an old `czkawka_gui_orbtk`). `czkawka_core` itself depends on `image_hasher` for the hard part (`czkawka_core/Cargo.toml`, "Needed by similar images"). Depending on `image_hasher` *is* the owner's policy applied correctly: we reuse the mature engine and its maintainer's work, and the code we write is the part that is specific to wupdedup (SQLite rows keyed by BLAKE3, rclone sources, `review[]` plan entries), which no library could own for us.

### 3.2 `czkawka_core` as a library, from source

| Question | Finding | Source |
|---|---|---|
| Public entry points for similar images | `SimilarImages::new(SimilarImagesParameters)`, setters from the `CommonData` trait (`set_included_paths`, `set_use_cache`, ...), `Search::search(&Arc<AtomicBool>, Option<&Sender<ProgressData>>)`, then `get_similar_images() -> &Vec<Vec<ImagesEntry>>`. Hashing, searching and grouping functions are all private (`fn`, `pub(crate) fn`) | `tools/similar_images/mod.rs:116-189`, `core.rs:35-480`, `traits.rs:24-58`, `common/tool_data.rs:104-239` |
| Designed for library use? | README says it "can be reused by other projects" and lists Czkawka Tauri, page-dewarp and Python bindings (`README.md:133-148`). No API docs beyond that, no semver policy, no stability promise. `SimilarImagesParameters::new` panics on an unsupported hash size (`mod.rs:136`); presets panic on bad input (`core.rs:871-889`) | `README.md`, `czkawka_core/README.md` |
| Input: local paths only? | Yes. It walks `included_directories`, but explicit files are accepted too: a path that is a file goes to `included_files` (`common/directories.rs:96-102`), so a list of local files can be passed. It cannot take bytes, in-memory images or precomputed hashes | `common/directories.rs:62-102`, `core.rs:211-225` |
| Output | Groups of `ImagesEntry { path, size, width, height, modified_date, hashes (empty), difference }`; `difference` is the distance to the group's parent, not pairwise | `mod.rs:32-41`, `core.rs:356-365` |
| Progress / cancellation | Good: `crossbeam_channel::Sender<ProgressData>` with stage and counts (`common/progress_data.rs:300-306`), cancellation by `AtomicBool` checked inside every parallel loop | `core.rs:79`, `core.rs:173`, `core.rs:401` |
| Errors | Strings from the `flc!` translation macro (Fluent, `i18n-embed`), e.g. `core_image_open_failed`; collected into `text_messages`, not typed errors | `localizer_core.rs:24-28`, `common/image.rs:126` |
| Global side effects | `set_number_of_threads` calls `rayon::ThreadPoolBuilder::build_global()` and panics if a pool already exists; a library user must avoid calling it | `common/threads.rs:43-47` |
| Breaking changes | Every release since 6.1.0 (2023-10) is a new major: 7.0 (2024-02), 8.0 (2024-10), 9.0 (2025-03), 10.0 (2025-08), 11.0 (2026-02), 12.0 (2026-06), 13.0 pending. Changelogs list "public API functions were slightly adjusted" (11.0), "modules ... split and reorganized, imports need to be adjusted" (10.0), core API settings replaced (13.0), cache format breaks almost every release | `CHANGELOG.md:1-9`, `:199`, `:290`; crates.io versions API |
| MSRV | 12.0.2: Rust 1.94.1; master: **1.99.0** (`czkawka_core/Cargo.toml` line 6). The local `~/.nix-profile` rustc is 1.97.1 and could not build master; the flake's fenix `stable` is fine as long as it tracks the newest stable | `czkawka_core/Cargo.toml`, crates.io |

### 3.3 Its cache

- Format: bincode 1.x (or JSON when `save_also_as_json`), one file per parameter set: `cache_similar_images_{hash_size}_{alg}_{filter}_{invariance}_{CACHE_IMAGE_VERSION}.bin` (`core.rs:982-995`, `common/cache.rs:37` sets version 130). Keyed by path string; entries invalidated by size and modified time. Written atomically since 13.0 (`CHANGELOG.md:21`).
- Location: `~/.cache/czkawka` via `directories-next`, overridable with `CZKAWKA_CACHE_PATH` (`common/config_cache_path.rs`, `CHANGELOG.md:369`).
- Can it be disabled? Yes, two ways: `set_use_cache(false)` (`common/tool_data.rs:118`, honoured at `common/cache.rs:384`, `:453`, `:509`), or simply never calling `set_config_cache_path`, in which case `get_config_cache_path()` returns `None` and no cache is used (`common/config_cache_path.rs:21-25`).
- Can it be replaced with our SQLite? No: there is no hook to supply cached hashes. So with A the choice is "duplicate the index in czkawka's path-keyed cache" or "rehash everything on every run". At 100k photos rehashing is roughly 1-3 CPU-hours of decoding per run (estimate from [similarity-options §7](similarity-options-2026.md#7-consequences-and-blast-radius)), and for cloud files it also means re-downloading.

The earlier doc listed the cache as a reason against A. Correction: the cache itself is not a blocker (it can be switched off); the blocker is that switching it off leaves no way to reuse our stored hashes.

### 3.4 Dependency weight and licences

Measured with `cargo tree -p czkawka_core -e normal --locked` on czkawka's lockfile at `76b4c3e`:

| | Unique crates (normal deps) | Native (C/C++) code | Notes |
|---|---|---|---|
| `czkawka_core` (master) | **301** (309 with build deps) | none at build time: only `cc` as a build dependency of `blake3`; `libbz2-rs-sys` is a pure-Rust port. ffmpeg/ffprobe are runtime binaries for the video tools | pulls `symphonia` (all audio codecs), `lofty`, `rusty-chromaprint`, `zip` with AES, `sevenz-rust2`, `lopdf`, `tar`, `ruzstd`, `quick-xml`, `toml`, `yaml-rust2`, `i18n-embed` + `rust-embed`, `trash`, `similario_core`, `imagia` |
| `image_hasher` 4.0.2, default `imagers` backend | **22** (incl. `image` 0.25 with no codecs; wupdedup enables the codecs it needs) | none | `rustdct`, `rustfft`, `serde`, `base64` |
| `image_hasher` 4.0.2, `unstable_imagia` backend | 27 | none | what czkawka 13 uses |
| wupdedup today (`modernize-2026`) | 179 | - | `czkawka_core` would add about 234 crate versions not already in this tree |

Feature flags to trim `czkawka_core`: none useful. Its only features are `blake_pure` and `xdg_portal_trash` (`czkawka_core/Cargo.toml`, `[features]`); master removed the old optional `heif`, `libraw`, `libavif` C features because `imagia` decodes those formats in pure Rust (`CHANGELOG.md:7`). Good news for both options: no C/C++ libraries are needed any more if we use `imagia`.

Licences across the 301 crates (from `cargo metadata`): overwhelmingly MIT / Apache-2.0 / BSD / Zlib / Unicode-3.0. Notable non-permissive or unusual ones: **MPL-2.0** for all 16 `symphonia` audio crates (file-level copyleft: fine to link, modifications to those files must be published), `bzip2-1.0.6` (`libbz2-rs-sys`, permissive), `imagia` "MIT AND BSD-2 AND BSD-3 AND IJG", `self_cell` "Apache-2.0 OR GPL-2.0-only" (Apache option available), `r-efi` "MIT OR Apache-2.0 OR LGPL-2.1+" (permissive option available). **No GPL-only crate** in `czkawka_core`. (The czkawka GTK app is GPL; Krokiet and Cedinia were relicensed to MIT in `#2220`, `CHANGELOG.md:38`, `:56`.) With B the licence surface is image_hasher (MIT OR Apache-2.0) plus whichever decoder we pick.

### 3.5 The earlier doc's reasoning, checked

| Earlier claim ([§3.8](similarity-options-2026.md#38-existing-tools-reuse-instead-of-diy), [§4](similarity-options-2026.md#4-why-this-over-the-alternatives)) | Holds? |
|---|---|
| Heavy (audio, archives, PDF, i18n, trash), no features to trim | **Holds**: 301 crates, two irrelevant features |
| About two breaking majors a year; 13.0 replaces the image stack | **Holds**: 8 majors since mid-2023; 13.0 replaces image-rs, libheif, libraw, rawler, little_exif with imagia (`CHANGELOG.md:19`) |
| Runs its own directory walk, cannot consume our index rows or cloud entries | **Mostly holds**, but overstated: it accepts a list of local file paths (`common/directories.rs:96-102`). It still cannot take cloud streams, bytes or hashes |
| Results carry no hashes | **Holds** (`core.rs:232-235`) |
| Own cache in `~/.cache/czkawka` | **Holds but is weak**: it can be disabled (§3.3); the real problem is no way to supply our hashes |
| Localized error strings | **Holds** (`flc!`), a nuisance, not a blocker |
| "czkawka never uses `preproc_dct()`, so it offers no true pHash" ([§10](similarity-options-2026.md#10-corrections-to-earlier-docs-found-during-this-research)) | **Holds, and is the strongest argument** given the owner's pHash choice, but the earlier doc did not use it in §4 |
| (missing) The mature reusable piece is image_hasher, so B already follows "favor mature OSS" | **Added here** (§3.1 reason 3) |
| (missing) MSRV churn | **Added here**: master needs Rust 1.99; each release raises it |

Verdict: the earlier recommendation holds, for better reasons than it gave.

### 3.6 Project health (affects both options, since image_hasher has the same maintainer)

- Very active: master pushed 2026-12-29; 13.0 in progress; image_hasher 4.0.2 on 2026-12-22.
- Bus factor 1: `qarmin` has 635 commits; the next contributor has 13 (`gh api .../contributors`). Since 2026-06-29, 36 of about 50 commits on master are his. He is the sole crates.io owner of image_hasher; image_hasher's original author `abonander` (168 commits, the old `img_hash`) is no longer active. This risk applies to B too, but B touches only image_hasher (small, stable interface, easy to fork) instead of the whole app core.
- Responsiveness to outside PRs: small fixes are merged within days to about six weeks (for example #2214 merged in 1 day, #2154 in 18 days, #2094 in 34 days). Larger feature PRs sit open for months: #2153 "Photo burst grouping for Similar Images" (open since 2026-12-04), #2059 "Reject perceptual hashes that encode no spatial content" (open since 2026-09-03), #2065, #2082 (open since September).
- Library-use requests: no issue or PR asks for a library-friendly `czkawka_core` API (searches for "czkawka_core", "library", "crate", "API" found none). The closest, #379 "import FILES to hash" (2021), was closed after the author explained the existing size pre-filter. No evidence either way that he would accept a "hash list in, groups out" API **(unverified; judgement: plausible for a small additive function, unlikely for Cargo features that split the crate)**.

### 3.7 The algorithm (what B copies)

- Hashes: image_hasher `HashAlg` `Mean`, `Gradient` (default), `VertGradient`, `DoubleGradient`, `Median`, `Blockhash`; sizes 8/16/32/64 per side (64 to 4096 bits) (`mod.rs:116-147`, `mod.rs:136`). No DCT, so no pHash.
- Optional orientation invariance: hashes the original plus mirror/flip (3 hashes) or all 8 rotations/flips (`core.rs:249-280`). Rejects all-zero and all-one hashes (`core.rs:282-284`).
- Search: a vendored, arena-based BK-tree (176 lines, derived from the MIT `bk-tree` 0.5 crate, `common/bk_tree/mod.rs:1`), queried in parallel in chunks of 1,000 (`core.rs:368-472`). Exact-match shortcut at tolerance 0 (`core.rs:579-584`).
- Grouping: a greedy "parent assignment" (each hash joins its closest parent; parents cannot become children) (`core.rs:474-559`), whose own comments admit it "is a little broken and works better with sorted data" (`core.rs:481`) and "I have no idea how to properly reparent it" (`core.rs:503`); then a union-find merge of overlapping groups (`core.rs:662-713`, `DisjointSet` at `core.rs:775-837`).
- Thresholds: `SIMILAR_VALUES` table; for 8x8 = 64-bit hashes VeryHigh 1, High 2, Medium 5, Small 7, VerySmall 14 (`mod.rs:25-30`).
- Match with the owner's choice: same hash library, same 64-bit size available, but not the DCT variant. Thresholds tuned for czkawka's hashes are a starting point only; our own evaluation set must set T1.

For a review-only tool B can also simplify: pairs within distance T1, union-find into groups, report each member's distance to the group's best (largest/original) file. The greedy reparenting exists mainly to keep czkawka's GUI groups compact; whether we need it is an evaluation question.

### 3.8 Integration sketches

**A. Depend on `czkawka_core`** (about 150 lines of ours, if we accept its hash):

```rust
let mut si = SimilarImages::new(SimilarImagesParameters::new(5, 8, HashAlg::Mean, FilterType::Lanczos3, false, false, GeometricInvariance::Off));
si.set_use_cache(false);                         // or let it keep a path-keyed duplicate of our index
si.set_included_paths(local_files_for_this_run); // cloud files: download to a temp dir first
si.search(&stop, Some(&progress_tx));
for group in si.get_similar_images() { /* map paths back to index rows / BLAKE3, build review[] */ }
```

- Fit with SQLite: none for hashes; we can only store its group output. Every run re-decodes (or relies on its cache).
- Fit with rclone: needs local files: temp download per run or `rclone mount` (FUSE, a new runtime dependency and failure mode).
- Upstream patches needed to fit properly, with **(judgement)** acceptance odds:
  1. Add a DCT / pHash option to `SimilarImagesParameters` and the cache key. Small, additive, likely accepted, but changes czkawka's settings UI and cache naming.
  2. Public "hashes in, groups out" function (skip traversal, decode and cache). Medium; plausible.
  3. Keep hashes in results (`ImagesEntry.hashes`). Small; plausible.
  4. Public hash-one-image-from-bytes helper. Small, but redundant: we would just call image_hasher.
  5. Typed, non-localized errors for library users. Large and cross-cutting; unlikely.
  6. Cargo features to drop audio, archive, PDF, video, trash, i18n. Large refactor touching all 14 tools; unlikely, against the grain of a "one core for our apps" crate.
  7. A semver/API stability promise. Policy, not code; no sign of it.
  Even with 1-3 merged, A ends up as "call an upstream function that runs image_hasher plus about 300 lines of grouping", while carrying 300 crates and two majors a year.

**B. Own finder on `image_hasher`** (about 400-600 production lines plus tests):

| Piece | Lines (est.) | Notes |
|---|---|---|
| Decode + orientation | 60-100 | `image` 0.25 + `apply_orientation()` and libheif for HEIC (earlier doc), or `imagia::Decode::new(bytes).orient(true).raw_preview(true)` exactly as czkawka does (`common/image.rs:73-83`), which is pure Rust but two weeks old. Works on a `Vec<u8>` from `rclone cat` |
| Hash | 30-50 | `HasherConfig::new().hash_size(8,8).hash_alg(Mean).preproc_dct().resize_filter(..)`, optional 8-orientation loop copied from `core.rs:249-280` |
| Store | 80-120 | `perceptual_hash(content_blake3, profile_id, hash)` + `hash_profile` table in the D1 SQLite index; hashed once per BLAKE3, never re-downloaded |
| Search | 40-180 | brute-force popcount (fine to a few hundred thousand), or copy czkawka's 176-line BK-tree, or SQL multi-index hashing as the earlier doc proposed |
| Group | 60-150 | union-find (about 40 lines) plus optional parent assignment copied from `core.rs:474-559` |
| `review[]` output | 80-120 | plan JSON entries with kind, distance, hash profile, suggested keeper |
| Tests | 200-300 | fixture images, threshold tables, hash-value regression test |

Attribution: copied functions carry a header comment naming czkawka, the commit and the MIT licence, and `LICENSE`/`NOTICE` keeps czkawka's MIT notice (and the `bk-tree` crate's, which czkawka's BK-tree credits).

### 3.9 Options rejected

- **A. Depend on `czkawka_core` now.** Rejected: cannot produce the chosen pHash, cannot take our hashes or cloud streams, returns no hashes, 300 crates with no trimming, a new major and higher MSRV every release, sole downstream users are its own apps. Its strengths (progress, cancellation, a tested grouping algorithm) are copyable.
- **A + upstream patches first (fork, patch, PR, depend on the fork).** Rejected for now: it fits the owner's policy in form, but the patches that matter most (hash-list API, Cargo features) are the ones least likely to land, and the result still drags in the unrelated tools. We would be maintaining a fork of a fast-moving app core to obtain about 300 lines of logic. Worth revisiting only if upstream shows interest in library users.
- **Depend on `czkawka_core` for pure functions only** (its public `BKTree`, `return_similarity_from_similarity_preset`). Rejected: these are the only public pieces; the grouping and hashing code is private; pulling 300 crates for a 176-line BK-tree and a threshold table is the worst trade.
- **Shell out to `czkawka_cli` and parse its JSON as the engine.** Rejected as the engine for the reasons in the earlier doc (no hashes, local paths, JSON shape changes between majors); kept as an optional second opinion for evaluation.
- **Write our own hashing too (no image_hasher).** Rejected: image_hasher is mature, permissively licensed, widely used and does the subtle part (resize filters, DCT, bit packing). This is exactly where "favor mature OSS" applies.

## 4. Before and after

| Aspect | Before | After (recommended) | If we had chosen A |
|---|---|---|---|
| Hash used | none | 64-bit pHash as chosen | czkawka's Gradient/aHash unless patch 1 lands |
| Hash storage | none | SQLite, keyed by BLAKE3, one hash per content across all clouds | czkawka cache keyed by local path, or none |
| Cloud-only files | not hashed | hashed from the `rclone cat` stream, once | downloaded to temp or FUSE-mounted every run |
| Dependencies | 179 crates | + about 25-40 (image_hasher, decoder) | + about 234 |
| Upgrade work | - | bump image_hasher with `image` 0.26 when it ships (hash values may change: recompute under a new hash profile) | adapt to a new czkawka major about twice a year, plus MSRV bumps |
| Upstream relationship | - | contribute fixes to image_hasher (and imagia if used); report grouping bugs to czkawka | depend on PRs to czkawka core landing |
| Our code | - | about 400-600 lines + tests, with attribution | about 150 lines + fork maintenance |

## 5. Consequences and blast radius

- **New code to own**: about 400-600 lines in a `similarity` module behind a small trait (`PerceptualHasher`, `NearSearch`), so swapping the search structure or even switching to `czkawka_core` later only touches that module.
- **Shared maintainer risk stays**: image_hasher has the same single maintainer as czkawka. Mitigation: it is small and dual-licensed, so forking it is cheap; pin the version and keep the hash-value regression test.
- **Hash-value churn**: image_hasher 3.0 changed hash values; any future major might too. The "hash profile" column (algorithm, size, filter, backend, crate major) makes this a recompute, not a data-loss event.
- **Licence**: no MPL audio crates, no translation assets. Copied czkawka code requires keeping its MIT notice.
- **Owner policy**: satisfied by reusing image_hasher (and its maintainer's decoder `imagia`, if chosen) and contributing back there; the DIY part is wupdedup-specific glue that no library offers.
- **Nothing outward-facing** is implied by this decision. Any fork, upstream issue or PR (image_hasher or czkawka) needs the owner's go-ahead at that moment, per plan 002.
- **Unchanged**: the earlier doc's staging (stage 0 metadata, stage 1 pHash, optional stage 2 embeddings), the review-only rule, and the plan/apply safety model.

## 6. Not in scope

- Choosing the decoder (`image` + libheif vs `imagia`) and the search structure (brute force vs BK-tree vs SQL multi-index hashing); both are stage-1 implementation choices, noted above only to size the work.
- Stage 2 embeddings, video similarity (`similario_core`, which `czkawka_core` also pulls in), stage 0 metadata matching.
- Writing any of this code now (D5 says after D1-D4).
- Contacting the czkawka maintainer, opening issues or PRs.
- Re-deciding the owner's pHash choice.

## 7. The question

**How should wupdedup get near-duplicate photo detection?**

1. **(Recommended) Own finder on `image_hasher`, copying czkawka's grouping with attribution** - reuses the mature engine czkawka itself uses, keeps the chosen pHash, hashes once per content from SQLite and rclone streams, and adds about 25-40 crates instead of about 234.
2. **Depend on `czkawka_core` as-is** - least code today, but cannot compute pHash, needs local files and rehashing or a second cache, and brings a new major about twice a year.
3. **Fork `czkawka_core`, upstream patches (pHash option, hash-list API, hashes in results), then depend on it** - follows the "fork and upstream" policy literally, but the patches that matter most are the least likely to land and the 300-crate weight stays.
4. **Use `czkawka_cli` as the engine via JSON** - zero library coupling, but no hashes, local paths only, and a JSON format that changes between majors; better kept as a second opinion.
