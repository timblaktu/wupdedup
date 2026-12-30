# Testing

All tests run offline and in parallel. Run them from the Nix dev shell (`nix develop -c ...`) so the toolchain matches `nix flake check`.

```bash
nix develop -c cargo test                      # everything (a few seconds once built)
nix develop -c cargo nextest run               # same tests, one process per test
nix develop -c cargo test --lib                # unit tests only
nix develop -c cargo test --test cli_test      # one integration suite
nix develop -c cargo test scan_is_reproducible # one test by name
nix develop -c cargo bench                     # benchmarks (not run by cargo test)
nix flake check                                # build, clippy, doc, nextest, fmt (the CI gate)
```

`cargo test -- --list` prints every test; there are no `#[ignore]`d tests.

## Suites

| Where | What |
|---|---|
| `src/**` (`#[cfg(test)]` modules; `src/db/tests.rs`) | Unit tests: config loading and layering, MIME detection, the index (schema, versioning, read-only open, pruning, queries), the dedupe safety gate and every strategy, plans (path keys, stable and order-independent action ids, id recomputation and malformed-action refusal on parse, unique move targets, remote groups delete-only), apply (journal resume skips done and retries refused, report-only writes nothing, remote actions refused without a read-write `[[rclone]]` table, groups naming an archive member refused whatever their kind), plans refusing kind `archive` and archive member keys (duplicate, kept file, move target), archive helpers (Takeout date from the zip name, provenance labels and mtime fallback, member keys, sidecar names, sidecar-to-media matching incl. `.supplemental-metadata` truncations, `(N)` counters, cut-short names, `title`, `-edited`), the journal (statuses, attempts, versioned file), rclone key/root helpers, rclone `lsjson` parsing from recorded rclone 1.75 output (keys, hashes, skipped directories and unknown sizes), SmugMug error paths against a local TCP port, the mock strategy, logging level parsing, profiler, capture metadata (every EXIF field from a fixture JPEG in memory and on disk, files without EXIF or without `DateTimeOriginal`, reset clocks, field normalization, capture extensions), the same-moment rule (sub-seconds and a camera required for images, a camera for videos, two contents per group, burst frames and other cameras apart, stable group ids), perceptual hashes (hex round trip, Hamming distance, image extensions, deterministic hash and oriented size, EXIF orientation applied before hashing, non-images and truncated JPEGs fail), the BK-tree (finds exactly what a brute-force scan finds, at several radii, over 400+ keys), czkawka's grouping (near hashes group, far ones do not, shared hashes lead a group also at threshold 0, no chaining beyond the threshold, deterministic) |
| `tests/integration_test.rs` | Scans through `LocalSource` and `scan_source` into a real index file: layouts, duplicates, nesting, special characters, large and zero-byte files, symlinks, permission errors, overlapping roots, rescans, persistence |
| `tests/cli_test.rs` | The `wupdedup` binary end to end (`assert_cmd`): scan, stats, dedupe report/dry-run/`--yes` per strategy, safety-gate refusals, exit codes, config file / env / flag precedence; plan/apply: scan -> plan -> edit (drop an action, keep another file) -> apply round trip, report-only apply, stale entries refused (changed, deleted, changed kept file), journal survives deleting and rescanning the index (done actions skipped), `--journal-file`, `review[]` never applied, byte-identical plans (file and stdout, delete and move), journaled move targets, non-plan files rejected; `[[archive]]` in `config.toml`: zip scanned next to `--local`, the cross-source match printed with its provenance, sidecar never listed, plan with 0 actions |
| `tests/archive_test.rs` | `ArchiveSource` over Takeout zips the tests build (`common::write_zip`): DoD scan with provenance `takeout:2024-01-15`, keys `<zip>!/<member>`, all four digests, MIME from content, rescan and pruning of a member gone from a rebuilt zip; sidecar metadata attached (new and old sidecar names), sidecars not indexed, album `metadata.json` indexed as a plain file; `open` streams a member; two Takeout parts in one bucket do not prune each other; an unreadable zip prunes nothing; DoD local-vs-archive duplicate is a cross-source group only: plans (delete, symlink, move) never name an archive member, apply leaves the zip byte-identical; `[[archive]]` config loading and its errors |
| `tests/similarity_test.rs` | Similarity stage 0 (P12) over photos built by `wupdedup::media::fixture` (tiny JPEGs with a hand-made EXIF segment; no binary fixtures): DoD the original and a re-encoded copy with the EXIF kept land in `review[]` with their evidence (capture in the index, exact copy listed but planned as a duplicate group, byte-identical plans, id stable across a rescan, review survives `Plan::parse`); different moments, burst frames without sub-seconds, captures without a camera, another camera body, identical content and files without EXIF do not make review items; DoD `apply --yes` (library and binary) never touches review files; a re-encoded copy inside a Takeout zip groups with the local original; a rescan drops a capture whose EXIF was stripped |
| `tests/property_tests.rs` | `proptest` properties of the index (consistency against a model, concurrent buckets, put/delete interleaving; 32 cases each) and of MIME detection (64 cases), plus `scan_is_reproducible` |
| `tests/rclone_test.rs` | `RcloneSource` against the real `rclone` binary over temp dirs, through an `alias` remote in a temp config file (never the user's): provider hashes in the index, cross-source grouping with a local scan, subdirectory pruning, failed listing keeps rows, `rclone cat` reads, missing binary error; mutations: a plan's remote deletes applied as one batch on a `read_write` remote (and skipped as done on re-apply), refusal without `read_write` or without a `[[rclone]]` table, stale remote entries refused (report-only and executed), `delete_batch` deletes only the listed paths (glob characters literal, directories and paths outside the root refused), `moveto` never overwrites; zips in a remote through `:archive:` (P7): kind `archive`, read-only (also as an `[[rclone]]` table), CRC-32 equal to the local zip reader's, sidecars skipped by name, provenance from the zip name or its mtime, never planned. Needs rclone on PATH (dev shell and flake check provide it) |
| `tests/phash_test.rs` | Similarity stage 1 (P13) over images generated by `wupdedup::similarity::fixture` (seeded scenes with a gradient, ellipses and bars; no binary fixtures): DoD a half-size export, a quality-40 recompression, a 4% crop, a PNG thumbnail and a copy stored sideways with an EXIF orientation tag group with the original in one `similar-image` review item with its evidence (threshold, profile, per-content hash, distance, oriented size), the exact copy is a duplicate group listed with them, two unrelated scenes stay out, plans are byte-identical and survive `Plan::parse`, a tighter threshold drops the crop, a threshold above 16 is refused; DoD hashes reused on rescan (`ScanReport.images` counts: 8 contents computed once, a rescan computes 0, new copies of known contents compute 0 and keep the group id, a changed file computes 1); an undecodable `.jpg` is recorded once and never retried; zip members are hashed through `open`, reuse the hash of an identical local file and group with the local original; DoD `apply --yes` (library and binary) never touches similar images, and `WUPDEDUP_SIMILARITY__PHASH_THRESHOLD` reaches `plan`; rclone (real binary, `alias` remote): no download without `phash = true`, with it each content downloaded once, a rescan downloads nothing (alias by MD5), and the remote copy identical to a local file is one content |
| `tests/smugmug_mock_test.rs` | The mock SmugMug source through the index |
| `tests/common/mod.rs` | `TestFixture` (temp dir with the index outside the scanned root, standard layouts, duplicate sets, DB lookups), `TestScenarioBuilder`, hash assertions, `write_zip` (fixture zips built at test time; no binary fixtures in the repo; EXIF JPEGs come from `wupdedup::media::fixture`, generated scenes and their resized/recompressed/cropped/rotated copies from `wupdedup::similarity::fixture`) |
| `benches/` | criterion: `scan_benchmark` (end-to-end scan of 1000 small files and of one 100 MB file), `db_benchmark` (index writes, queries, concurrency), `hash_benchmark` (BLAKE3 alone) |

## Conventions

- Every test uses its own `tempfile` directory or `DB::open_in_memory()`. Nothing needs to run serially.
- CLI tests start the binary through the `wupdedup(cwd)` helper in `tests/cli_test.rs`, which clears the environment and sets the working directory to the test's temp dir, so a developer's `config.toml`, `.env` or `WUPDEDUP_*` variables cannot change results.
- Do not mutate the process environment in tests (`std::env::set_var` is `unsafe` in edition 2024 and races with parallel tests). Use `Config::load_from(dir, Some(env_map))` for config tests, or `Command::env` in CLI tests.
- No wall-clock assertions in tests. Timing belongs in `benches/`.
- Test wupdedup's own behaviour, not `std` or `blake3`.
- Dependencies are built with `opt-level = 2` in the dev profile (`Cargo.toml`), which keeps SQLite and BLAKE3 fast in tests; the crate itself stays at `opt-level = 0`.

Dev dependencies: `tempfile`, `pretty_assertions`, `proptest`, `assert_cmd`, `predicates`, `criterion`, `serde_json` (FileInfo round-trip tests).

## Benchmarks

```bash
nix develop -c cargo bench --bench scan_benchmark
nix develop -c cargo bench -- --save-baseline before   # then, after a change:
nix develop -c cargo bench -- --baseline before
```

Results go to `target/criterion/` (or `$CRITERION_HOME`, `./.criterion` in the dev shell).

## Coverage

`scripts/test_coverage.sh` runs `cargo tarpaulin` (installing it with `cargo install` if missing) and writes `tarpaulin-report.html` and `cobertura.xml`.

## CI

`nix flake check` is the gate: it builds the crate and runs clippy (`--all-targets -D warnings`), rustdoc, nextest and rustfmt. `.github/workflows/test.yml` predates the flake (OS/toolchain matrix, deprecated actions) and is due to be replaced by a thin workflow that runs `nix flake check`.
