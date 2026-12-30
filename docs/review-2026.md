# wupdedup code review (2026-12-29)

Scope: branch `modernize-2026` at `4d81be2`, read end to end: `src/`, `tests/`, `benches/`, `flake.nix`, `Cargo.toml`, `.github/workflows/test.yml`, `scripts/`, `docs/`, `README.md`, `.gitignore`, `config.smugmug.example.toml`. Method: static reading only. Nothing was built, run or tested for this review, so every runtime claim below comes from reading the code, not from running it. Line numbers refer to this commit. Companion document: [upgrade-audit-2026.md](upgrade-audit-2026.md) (dependency and toolchain inventory). This review does not repeat that inventory, it cites it.

Severity scale: **CRIT** = can destroy user data or leak secrets; **HIGH** = a core feature is broken or a documented promise is false; **MED** = correctness or maintainability debt; **LOW** = cleanup.

## Summary: top 5 issues

1. **CRIT - a stale hash index can make `dedupe` delete a file whose content has changed.** The hash index is one global table shared by all buckets (`src/db/mod.rs:9-11`). On rescan, `put_with_indexes` inserts a new `hash:key` entry but never removes the old one (`src/db/mod.rs:103-112`), and `Bucket::delete` does not touch the indexes (`src/db/mod.rs:146-155`). `find_duplicates` reads that index straight (`src/db/mod.rs:269-297`), and the engine deletes without re-hashing (`src/dedupe/mod.rs:126-131`). Scenario: `a.jpg` and `b.jpg` are identical at scan time. You edit `b.jpg` and rescan. The index still holds `oldhash:b.jpg` next to `oldhash:a.jpg`, so `dedupe --strategy delete` deletes your edited `b.jpg`.
2. **CRIT - symlinks and overlapping scan roots lead to "delete the only copy".** The walker keeps symlinks, because it only filters out directories (`src/storage/local.rs:69-72`), and it hashes the symlink's target (`src/storage/local.rs:45`). So a link and its target land in the same duplicate group. Nothing checks for symlinks or for identical inodes (same `dev`/`ino`) before acting (`src/dedupe/mod.rs:36-65`). Two ways this deletes data. (a) If the link's path sorts first, it becomes the "original" (`src/main.rs:329`), the real file is deleted, and the link is left dangling. Under the symlink strategy, the real file is instead replaced by a link to the link, a loop (`src/dedupe/mod.rs:180-181`). (b) Root paths are never canonicalized (`src/main.rs:108-112`, `src/config/mod.rs:39-50`), and the bucket name is always `local` (`src/storage/mod.rs:70`). So `scan --local photos` followed by `scan --local /home/u/photos` indexes the same file under two keys, and `dedupe` deletes one of the two paths, which is the only copy.
3. **CRIT - there is no confirmation step, yet README promises one.** `--auto` does nothing: the non-auto branch only writes a debug log "Would prompt..." and then acts (`src/dedupe/mod.rs:70-76`). README advertises `wupdedup dedupe --strategy delete` as "Interactive mode (prompts for each duplicate)" (`README.md:63-64`). In reality it deletes everything, with no prompt.
4. **HIGH - SmugMug support does not work, and it silently writes made-up data into the real index.** OAuth is a placeholder that sends `Bearer <access_token>` (`src/storage/smugmug.rs:68-73`). The user URL uses `api_key` as the user name (`src/storage/smugmug.rs:76-79`). The structs use snake_case field names, while SmugMug's JSON is PascalCase (`src/storage/smugmug.rs:11-45`). On any failure, the "real" strategy inserts mock albums and images into the DB (`src/storage/smugmug.rs:129-152`, `163-185`). Known regression (finding 1 of the audit): commit `15aac54` replaced the `smugmug` crate integration from `634f11a` with this raw `reqwest` client, while `README.md:369-373` still says the crate is used. Even working, it could not dedupe across storage: local files are hashed with BLAKE3 (`src/storage/local.rs:44-60`), SmugMug stores MD5 (`src/storage/smugmug.rs:196`).
5. **CRIT - SmugMug credentials are committed on `main`, and `.env` is not gitignored here.** `main` is still the Go code base, with a tracked `.env` from commit `eb47728`. That file holds non-empty `WDD_SMUGMUG_API_KEY`, `API_SECRET`, `USER_TOKEN` and `USER_SECRET` values (34/66/34/66 characters; values not printed here), and it is on `origin/main` on GitHub. This branch removed the file in `760d235`, but it is still in this branch's history (merge-base `eb47728`). The Rust code still reads `.env` (`src/config/mod.rs:96-99`), and `.gitignore` does not list `.env` or `config.local.toml` (`.gitignore:1-20`).

Other notable findings: the config layering is inverted, because CLI defaults always override the config file (section 1.4). The CI workflow is stale and would very likely fail as written (section 6). The ignored property test would fail if run, and CI runs it (section 3.3). Perceptual hashing is advertised but `image_hasher` is never used (audit finding 1; `Cargo.toml:53-55`).

---

## 1. Architecture fitness

### 1.1 Strategy trait (`StorageStrategy`)

| # | Sev | Finding | Evidence |
|---|---|---|---|
| A1 | HIGH | The trait only covers *scanning*. Nothing abstracts read, delete, move or link, so the dedupe engine calls `std::fs` directly. The pattern stops at the exact point where cloud support would matter: a SmugMug duplicate can never be acted on. | `src/storage/mod.rs:14-19`; `src/dedupe/mod.rs:126-225` |
| A2 | HIGH | The hash algorithm is not part of the contract. Local entries carry BLAKE3 and SmugMug entries carry MD5, so no cross-backend hash group can ever form. That cross-backend case is the tool's stated purpose ("multicloud ... deduplication", `Cargo.toml:6`). | `src/storage/local.rs:44-60`; `src/storage/smugmug.rs:196`; `src/storage/smugmug_mock.rs:50` |
| A3 | MED | The relationship is inverted: the strategy writes into a mutable `StorageStrategyContext` (counters, an `Option<Bucket>`) instead of returning a stream of entries. As a result, every backend re-implements DB writes and index metadata itself. | `src/storage/mod.rs:22-28,56-60`; `src/storage/local.rs:94-109`; `src/storage/smugmug.rs:189-214`; `src/storage/smugmug_mock.rs:90-113` |
| A4 | MED | Each backend has its own `FileInfo` with different fields: local `file_type` + `DateTime`, SmugMug `mime_type` + `String`, mock `file_type` + `String` + dimensions. The dedupe engine deserializes every bucket's records as the *local* `FileInfo` (`src/main.rs:307`). The real SmugMug records fail that by luck (no `file_type`). Mock records *do* deserialize as local paths (`smugmug://...`), and the only reason they are not acted on is that `path.exists()` is false (`src/main.rs:310`). Nothing in the type system stops a cloud record from reaching `fs::remove_file`. | `src/storage/local.rs:127-134`; `src/storage/smugmug.rs:235-242`; `src/storage/smugmug_mock.rs:151-162` |
| A5 | MED | Bucket names are hard-coded in three places, and they disagree: `scan` registers `local`/`smugmug`, `dedupe` checks `["local","smugmug"]`, and `stats` checks `["local","smugmug","test","bucket1","bucket2"]`, test names that leaked into production code. A new backend would be invisible to `dedupe` and `stats`. | `src/storage/mod.rs:70,85`; `src/main.rs:195`; `src/main.rs:366` |
| A6 | LOW | `name()` is `#[allow(dead_code)]`, and the mock returns `smugmug_mock` while its context is named `smugmug`. `LocalConfig::specified()` always returns `true`. | `src/storage/mod.rs:17-18`; `src/storage/smugmug_mock.rs:127-129`; `src/config/mod.rs:35-37` |

Verdict: the trait is fine for a scanner plug-in, but it is not yet the abstraction this project needs. A better shape: `list() -> Stream<Entry>`, where `Entry { backend, id, size, mtime, hashes: {algo -> digest} }`, plus an optional `Mutator` capability (`delete`, `move`, `link`) that the dedupe engine asks for before acting. This is proposal 17.

### 1.2 Async + rayon split

| # | Sev | Finding | Evidence |
|---|---|---|---|
| B1 | MED | The local scan is fully synchronous (`walkdir` plus a rayon `par_iter`) inside an `async fn` running on a tokio worker. It blocks the executor for the whole scan. With today's sequential `for context in &mut contexts` loop (`src/main.rs:157-168`) that costs nothing, but it would starve concurrent network scans (e.g. `tokio::join!` local + SmugMug, which `tests/integration_test.rs:275` already does). Fix: `spawn_blocking`, or keep the local scan synchronous and make only the network async. | `src/storage/local.rs:64-91` |
| B2 | MED | "Streaming / O(1) memory" is false. All `DirEntry`s are collected, then all `FileInfo`s, before anything is written. | `src/storage/local.rs:68-73,79-91`; claim at `README.md:254` |
| B3 | MED | One redb write transaction (with an fsync) per file. A large tree pays N durable commits. README says "Database writes are batched". | `src/storage/local.rs:94-109`; `src/db/mod.rs:100-129`; claim at `README.md:255`, `docs/ARCHITECTURE.md:188` |
| B4 | MED | Every file is hashed in full, even when its size is unique. The usual first pass (group by size, hash only colliding sizes) is missing, even though a size index exists. Rescans re-hash everything: there is no `(size, mtime)` shortcut, despite "Smart caching: Embedded database prevents redundant work". | `src/storage/local.rs:25-41`; `src/db/mod.rs:114-119`; claim at `README.md:128` |
| B5 | LOW | Each file is opened twice: once for MIME sniffing, once for hashing. | `src/content/mod.rs:6-8`; `src/storage/local.rs:30,33,45` |
| B6 | LOW | `tokio` with `features = ["full"]` is only needed for the HTTP client and the mock's `sleep`. | `Cargo.toml:19`; `src/storage/smugmug_mock.rs:65,81` |

### 1.3 redb schema and indexes

Current layout: one table per bucket (`TableDefinition<&str, &[u8]>`, JSON values; `src/db/mod.rs:58`), plus three **global** index tables `idx_hash`, `idx_size` and `idx_type`, with string composite keys `"<value>:<file_key>"` mapped to `file_key` (`src/db/mod.rs:9-11,107-126`).

| # | Sev | Finding | Evidence |
|---|---|---|---|
| D1 | CRIT | The indexes are not scoped by bucket. `Bucket::find_duplicates` iterates the whole global `idx_hash` (`src/db/mod.rs:270-288`), so the `local` report also includes SmugMug keys. With both backends scanned, every group is printed and counted twice, once per bucket loop (`src/main.rs:204-245`). When acting, `bucket.get(key)` silently misses keys that belong to the other bucket (`src/main.rs:305`). | `src/db/mod.rs:269-297` |
| D2 | CRIT | Index entries are never removed: not on update, when a file's hash changes (`src/db/mod.rs:103-112` inserts the new entry only), not on `delete` (`src/db/mod.rs:146-155`), and not when a file disappears from disk. There is no "seen in this scan" marker either. This is the root cause of summary item 1. | as cited |
| D3 | MED | Hand-rolled composite string keys stand in for what redb provides natively: `MultimapTableDefinition<&str /*hash*/, (&str /*bucket*/, &str /*key*/)>` would remove the `find(':')` parsing (`src/db/mod.rs:281-282`) and the prefix-scan loops (`src/db/mod.rs:202-206,228-232,254-258`). | as cited |
| D4 | MED | No schema version or metadata table, and no migration story. README tells contributors to "Consider migration strategy" (`README.md:360-364`). The redb 2 -> 5 upgrade drops the v2 file format (audit finding 3, `docs/upgrade-audit-2026.md:13`), which is a good moment to add a `meta` table with `schema_version` and refuse old files with a clear "delete and rescan" message. | `src/db/mod.rs:30-51` |
| D5 | MED | Read-only commands write to the DB. `DB::open` uses `Database::create` and opens a write transaction (`src/db/mod.rs:34-45`), and `bucket()` opens another write transaction every time it is called (`src/db/mod.rs:61-65`). So `stats` or `dedupe --dry-run` in the wrong directory silently creates an empty `wupdedup.db` and reports "No duplicate files found". | as cited; `src/main.rs:191,363` |
| D6 | LOW | Paths are stored as keys via `to_string_lossy()`, so two non-UTF-8 names can collide, and the key no longer round-trips to a path. | `src/storage/local.rs:96` |
| D7 | LOW | `idx_size`/`idx_type` and `find_by_*` are unused outside tests (README admits this at `README.md:438`). The size index is stored as decimal strings, so it cannot answer range queries. | `src/db/mod.rs:190-266` |

### 1.4 Config layering

The documented order is "CLI > env > .env > config.toml" (`README.md:78-81`, `README.md:209`). The real behaviour differs:

| # | Sev | Finding | Evidence |
|---|---|---|---|
| C1 | HIGH | CLI defaults always win. `log_level`, `db_file` and `profile` are clap args with defaults, and they are assigned over the loaded config unconditionally. So `db_file` and `log_level` from `config.toml` (or `WUPDEDUP_*` env read by the config crate) are ignored, and `profile.enabled = true` in the config is reset to `false`. | `src/main.rs:21-28,99-101` |
| C2 | HIGH | The env separator is `"_"`, so `WUPDEDUP_DB_FILE` maps to `db.file`, `WUPDEDUP_LOCAL_ROOT_PATH` to `local.root.path`, and `WUPDEDUP_SMUGMUG_API_KEY` to `smugmug.api.key`. None of the documented env vars reach the snake_case fields through the config crate. `WUPDEDUP_LOG_LEVEL`/`WUPDEDUP_DB_FILE` only work because clap reads them itself (`env = ...`). | `src/config/mod.rs:107-111`; docs at `README.md:85-94`, `config.smugmug.example.toml:32-37` |
| C3 | MED | Three different default DB names: `wupdedup.bolt.db` (a Go/BoltDB leftover) in the config defaults, `wupdedup.db` from clap and the example config. | `src/config/mod.rs:93,125`; `src/main.rs:24`; `config.smugmug.example.toml:5` |
| C4 | MED | `config.toml`, `config.local.toml` and `.env` are read from the *current directory*. This makes the CLI tests depend on whatever the repo root contains (see T6). | `src/config/mod.rs:97-104` |
| C5 | HIGH | The README config example uses Go-era SmugMug keys (`url`, `user_token`, `user_secret`, `destination`, ...). Following it makes `try_deserialize` fail, because `access_token`/`access_token_secret` are required. | `README.md:109-118` vs `src/config/mod.rs:53-63` |
| C6 | LOW | The `--smugmug` flag only checks that credentials exist. It does not restrict the scan to SmugMug, and `--local` does not exclude a configured SmugMug. | `src/main.rs:43-44,108-117` |
| C7 | LOW | The only env-override test sets and restores variables but asserts nothing. | `src/config/mod.rs:213-236` |

### 1.5 Structure

- **MED** `main.rs` declares its own module tree (`mod config; ... mod storage;`, `src/main.rs:1-7`) on top of `lib.rs` (`src/lib.rs:1-7`). Every module is compiled twice. Every unit test runs twice (once in the lib target, once in the bin target). Items used only by the bin or only by the lib look dead in the other, which explains most of the `#[allow(dead_code)]` scattered through `db`, `content`, `config`, `logging` and `profiler` (e.g. `src/db/mod.rs:87,133,145,157,165,191,217,243,299,316`). Fix: `use wupdedup::{...}` in `main.rs`.
- **MED** `run_dedupe` is a ~180-line function that mixes reporting, policy and actions. It reloads every bucket's duplicates twice (`src/main.rs:213,297`), parses the size through an untyped `serde_json::Value` (`src/main.rs:235-240`), and drops engine errors with `if let Ok(...)` (`src/main.rs:331`).
- **LOW** The profiler is a stub: three `TODO` modes, and `output_file` is never set (`src/profiler/mod.rs:12,20,36,40,44`). Logging level parsing is copy-pasted (`src/logging.rs:7-14,40-47`).

---

## 2. Correctness risks in dedupe actions

How the dedupe path works today (`src/main.rs:290-345`, `src/dedupe/mod.rs:30-227`):

```
dedupe
├─ find_duplicates()      ──► GLOBAL idx_hash, possibly stale (D1, D2)
├─ get(key) -> FileInfo   ──► any bucket parsed as a local path (A4)
├─ path.exists()          ──► follows symlinks, check-then-act (TOCTOU)
├─ paths.sort(); [0]=keep ──► lexical order, no policy, may keep a symlink
└─ APPLY_STRATEGY         ──► no re-hash, no inode check, no prompt, no journal
```

| # | Sev | Risk | Evidence | Fix direction |
|---|---|---|---|---|
| R1 | CRIT | Delete with no content check: a stale index (D2) or a file modified since the scan is treated as a duplicate. | `src/dedupe/mod.rs:126-131` | Right before acting, re-hash (or at minimum check size + mtime against the index, then re-hash) both the kept file and the duplicate; skip on mismatch. |
| R2 | CRIT | Symlink entries are indexed with the target's hash (the scan uses `lstat` for size, `open` for content). A link can become the kept "original", and its target is then deleted. | `src/storage/local.rs:27,37,45,69-72`; `src/main.rs:329`; `src/dedupe/mod.rs:36-40` | Skip non-regular files during scan (`file_type().is_file()`); before acting, require `symlink_metadata().is_file()` for both files. |
| R3 | CRIT | Same file under two keys (relative vs absolute root, a bind mount, or a symlinked parent directory) gets deleted. | `src/main.rs:108-112`; `src/config/mod.rs:39-50`; `src/dedupe/mod.rs:60-65` | Canonicalize roots, store absolute keys, and refuse to act when `(dev, ino)` of the kept file and the duplicate are equal. |
| R4 | CRIT | No confirmation (`--auto` is a no-op), contradicting the README. | `src/dedupe/mod.rs:70-76`; `README.md:63-64` | Make report-only the default and require `--yes` for destructive strategies; implement the prompt or remove the claim. |
| R5 | HIGH | Symlink strategy is not atomic: `remove_file` then `symlink`. If `symlink` fails (EEXIST race, EPERM, a filesystem without symlinks), the path is gone. If the kept path is relative (the root was given relative), the new link resolves relative to the *duplicate's* directory and dangles. | `src/dedupe/mod.rs:177-193` | Create `dup.wupdedup-tmp` as a link to the canonical original, then `rename` it over the duplicate. |
| R6 | MED | Move: check-then-rename on the target name (TOCTOU), and the collision suffix is a whole-second timestamp that is never re-checked. Three same-named duplicates in one second: the third `rename` overwrites the second (POSIX `rename` replaces). The content survives through the kept original, but "move" no longer means "nothing lost from the moved set". | `src/dedupe/mod.rs:137-168` | `renameat2(RENAME_NOREPLACE)` or `hard_link` + `unlink`, with a counter loop; or keep the relative path the way Archive does. |
| R7 | MED | Archive silently overwrites an existing file at the archive path (e.g. from a previous run). Absolute paths only lose their leading `/`; relative paths go in as-is, so two different roots can map to the same archive path. | `src/dedupe/mod.rs:202-218` | Fail or suffix when the target exists; store root id + relative path. |
| R8 | MED | Move and Archive across filesystems fail with EXDEV (`rename` only). That is safe, but the feature breaks for the common "archive to another disk" case, and the error is downgraded to a `warn` + `skipped`. | `src/dedupe/mod.rs:162,212,100-103` | Copy, fsync, verify the hash, then unlink, as an explicit fallback. |
| R9 | MED | No action journal: after a Move (flattened file names) the original location cannot be recovered, and the DB is not updated after actions (`docs/ARCHITECTURE.md:175` claims it is). The next `dedupe` relies on `exists()` to skip what is gone. | `src/dedupe/mod.rs:133-175`; `src/main.rs:310` | Write a JSONL manifest (`action, from, to, hash, time`) before each action; remove or mark the index entries afterwards. |
| R10 | MED | Keep policy is "first path in byte order". Nothing like keep-oldest, prefer-root or shortest-path. Whichever path sorts first wins (uppercase before lowercase, `/abs` before `rel`). | `src/main.rs:327-329` | `--keep {first,oldest,newest,path-prefix=...}`. |
| R11 | LOW | Hard links are reported as duplicates and "space freed" is counted, although deleting one link frees nothing. | `src/dedupe/mod.rs:68,81-84` | Group by `(dev, ino)` first. |
| R12 | LOW | Errors are swallowed at two levels: per file (`warn` + `skipped`, `src/dedupe/mod.rs:100-103`) and per group (`if let Ok`, `src/main.rs:331`). Exit code 0 even when every action failed. | as cited | Non-zero exit when any action fails. |

**Dry-run guarantees.** The engine's dry run is sound for filesystem effects: `apply_strategy` returns before any `fs` call (`src/dedupe/mod.rs:111-123`), and a CLI test verifies the files survive (`tests/cli_test.rs:331-348`). Caveats: (1) a dry run still writes the DB file and creates tables (D5); (2) dry-run counts are optimistic, since collisions, EXDEV and permission errors are not simulated, and on non-Unix a dry-run Symlink reports `Symlinked` while the real run reports `Skipped` (`src/dedupe/mod.rs:120` vs `195-199`); (3) `--dry-run` without `--strategy` is the same as `--show-only` (`src/main.rs:347-351`). These two flags could be merged.

---

## 3. Test quality

### 3.1 Inventory (static count with `rg`, not executed)

| Suite | File | Tests |
|---|---|---|
| Unit (in-module) | `src/**` | 58 (config 5, content 7, db 10, dedupe 7, logging 2, profiler 7, local 2, storage 8, smugmug 7, mock 3) |
| Integration | `tests/integration_test.rs` | 14 |
| Integration (older duplicate) | `tests/integration.rs` | 5 |
| CLI | `tests/cli_test.rs` | 15 |
| SmugMug mock | `tests/smugmug_mock_test.rs` | 3 |
| Property | `tests/property_tests.rs` | 12 (11 proptest + 1 ignored) |
| **Total distinct** | | **107**. Because of the duplicate module tree (section 1.5) the 58 unit tests run twice, so about 165 test executions per `cargo test` |

README claims "99 tests total, 96+ passing", with 43 unit and 11 CLI, and leaves out `integration.rs` and `smugmug_mock_test.rs` (`README.md:232-236`, again at `README.md:373`).

### 3.2 Slow property tests (~3 min in debug)

Likely causes, by inspection:

- Default proptest config (256 cases) on DB-heavy properties. Each case creates a fresh redb file, and every `put` is its own fsync'd commit: `prop_db_consistency` does up to 50 commits per case (`tests/property_tests.rs:54-88`), `prop_db_atomicity` up to 30 commits plus O(n^2) `exists` checks (`tests/property_tests.rs:295-333`), and `prop_concurrent_consistency` spawns up to 10 threads x 20 commits, plus a write transaction per `bucket()` call (`tests/property_tests.rs:118-165`).
- `opt-level = 0` for all dependencies, so redb and serde run in unoptimized debug code (`Cargo.toml:86-87`).
- The dev shell forces `RUST_TEST_THREADS = "1"` (`flake.nix:199`), which serializes every test binary's tests.
- 7 of the 12 properties test `std` or `blake3`, not wupdedup: `prop_hash_deterministic` (`:11-28`), `prop_hash_collision_resistance` (`:31-51`), `prop_path_handling` (`:91-115`), `prop_file_size_accuracy` (`:168-181`, up to 100 KB writes x 256), `prop_unique_files_unique_hashes` (`:260-292`), `prop_path_normalization` (`:336-356`), `prop_file_content_preservation` (`:359-382`). The same goes for `tests/integration.rs:68-116` and the hash micro-benchmarks (`benches/hash_benchmark.rs:5-106`).

Cheap fixes: delete those 7. Use `ProptestConfig::with_cases(32)` for the DB properties. Open test DBs with `Durability::None` writes (still available in current redb as `WriteTransaction::set_durability`). Add `[profile.dev.package."*"] opt-level = 2`. Drop `RUST_TEST_THREADS=1`.

### 3.3 The one ignored test

`prop_scan_reproducible` (`tests/property_tests.rs:209-257`) is marked `#[ignore] // This test is slow and async`. It is neither slow (10 tiny files) nor a property test. By inspection it **would fail**: both DB files are created *inside the directory being scanned* (`:230-231`, `:244-245`). The first scan sees 10 files + `db1.db` and the second sees 10 + `db1.db` + `db2.db`, so `assert_eq!(context1.file_count, context2.file_count)` (`:254`) cannot pass. The CI workflow runs exactly this with `--ignored` (`.github/workflows/test.yml:62-64`). Fix: put the DBs in a sibling tempdir, compare stored hashes rather than counts, make it a `#[tokio::test]`, and un-ignore it.

### 3.4 Gaps and weak assertions

| # | Sev | Gap | Evidence |
|---|---|---|---|
| T1 | HIGH | No regression test for any CRIT item: rescan after a content change (stale index), symlink in the tree followed by dedupe, same file under two roots, cross-bucket `find_duplicates`. `test_rescan_idempotency` only checks the count. | `tests/integration_test.rs:422-448` |
| T2 | HIGH | The symlink scan test asserts only `file_count > 0`, so the hash-the-target behaviour goes unchecked. | `tests/integration_test.rs:355-388` |
| T3 | HIGH | The Symlink strategy has no test at all (unit or CLI). The Archive CLI test never checks that the archived file exists. Move collisions are untested. | `src/dedupe/mod.rs:269-408`; `tests/cli_test.rs:470-475` |
| T4 | HIGH | SmugMug unit tests depend on the network: `test_smugmug_scan_with_mock_data` and `test_smugmug_context_integration` pass *because* the real HTTP call fails and the fallback fabricates 8 images. Offline they fail fast; online they hit `api.smugmug.com`. `test_smugmug_authentication` locks in the placeholder `Bearer` token. Contradicts "All tests run offline" (`README.md:380`). | `src/storage/smugmug.rs:270-283,333-358,360-372` |
| T5 | MED | Wall-clock assertions in functional tests are flaky on loaded CI runners and in debug builds: 1000 files < 5 s, 100 MB < 3 s, index query < 10 ms. | `tests/integration_test.rs:98,119`; `src/db/mod.rs:597,605` |
| T6 | MED | CLI tests are not hermetic: the binary runs with the repo root as cwd and loads `config.toml`, `config.local.toml` and `.env` from it (C4). A developer's local config changes the results. `test_invalid_directory_error` even runs without `--db-file`, so it may create `wupdedup.db` in the repo. | `tests/cli_test.rs:250-260`; `src/config/mod.rs:97-104` |
| T7 | MED | Tests that cannot fail: `logging` re-implements the match instead of calling the code, and asserts `contains(level) \|\| true`. | `src/logging.rs:75-99,113` |
| T8 | MED | The config env test asserts nothing (C7). `Config::load` is never tested. | `src/config/mod.rs:213-236` |
| T9 | LOW | Unix-only imports (`std::os::unix`) in integration tests break the Windows CI matrix. | `tests/integration_test.rs:322,358`; `.github/workflows/test.yml:19` |
| T10 | LOW | Unused scaffolding: `#[rstest]` without fixtures on every integration test, `#[serial]` on a test that already uses its own tempdir, unused `TEST_MUTEX` and `generators`. `tests/integration.rs` duplicates `integration_test.rs`. | `tests/integration_test.rs:15,187`; `tests/common/mod.rs:12,290-304`; `tests/integration.rs:30-189` |

Good parts worth keeping: `TestFixture` keeps the DB outside the scanned root (`tests/common/mod.rs:27-40`); the dedupe unit tests cover missing original and missing duplicate (`src/dedupe/mod.rs:356-392`); the CLI tests do real scan -> dedupe -> filesystem checks (`tests/cli_test.rs:303-369`).

---

## 4. SmugMug integration state

| Aspect | State | Evidence |
|---|---|---|
| Client | Raw `reqwest`, because `15aac54` replaced the `smugmug` crate integration from `634f11a` (known finding; audit `docs/upgrade-audit-2026.md:12`). `smugmug = "0.6"` is still declared but unused. | `src/storage/smugmug.rs:1-117`; `Cargo.toml:51` |
| Auth | Not OAuth 1.0a: `authenticate()` logs a warning and returns `Bearer <access_token>`. SmugMug API v2 needs signed OAuth 1.0a requests, so every real call would get 401. | `src/storage/smugmug.rs:68-73` |
| Endpoints | `/user/{api_key}/albums` uses the API key where the user nickname belongs (`user_nickname` exists in config but is never used). No pagination. | `src/storage/smugmug.rs:76-79`; `src/config/mod.rs:59-60` |
| Response mapping | The structs have no `#[serde(rename_all = "PascalCase")]` (SmugMug returns `Response`, `Album`, `AlbumImage`, `ArchivedMD5`, `ArchivedSize`, `FileName`), so even an authenticated response would not deserialize. | `src/storage/smugmug.rs:11-45` |
| Failure mode | **Silent fabrication**: any error during the album or image fetch inserts mock albums and images into the real `smugmug` bucket. `md5 = format!("{:032x}", i)` repeats across albums, which creates fake duplicate groups, and a missing MD5 becomes `"unknown"`, which turns every hash-less image into one giant group. | `src/storage/smugmug.rs:129-152,163-185,177,196` |
| MIME | Hard-coded `image/jpeg` (videos, PNG and HEIC would all be "jpeg"). | `src/storage/smugmug.rs:197` |
| Mock mode | An explicit `mock_mode = true` uses `MockSmugMugStrategy`: 3 albums / 16 images, deterministic, with an artificial 100 ms + 3 x 50 ms of `sleep`. `md5 = i*12345` repeats across albums (probably intended, to produce duplicates, but undocumented). `file_type = "image"` is not a MIME type. Mock mode still requires a non-empty `api_key`, because `specified()` runs before `valid()`. | `src/storage/smugmug_mock.rs:44-56,65,81,97`; `src/storage/mod.rs:76`; `src/config/mod.rs:66-74` |
| Upstream | `smugmug` 0.9+ has `v2::oauth` login helpers and `Image::original_width/height`; latest is 0.11 (audit finding 2). Re-adopting it closes both "Known Issues" in README (`README.md:435-436`). | `docs/upgrade-audit-2026.md:12` |
| Cross-storage matching | Impossible as designed: local BLAKE3 vs SmugMug MD5 (A2). Cheapest bridge: compute MD5 for local files too (in the same read pass as BLAKE3, so I/O stays the same), and match on `(size, md5)` across backends. | `src/storage/local.rs:44-60` |

Recommendation: remove the silent fallback now (S), so failures return errors. Then decide the backend between re-adopting `smugmug` 0.11 and finishing the raw client with a real OAuth 1.0a signer. The crate is the lower-risk path. Either way, add `wiremock`-style HTTP fixtures (the dev-dependency is already declared but unused, audit finding 1) so tests stay offline.

---

## 5. Docs drift

| # | Claim | Reality | Evidence |
|---|---|---|---|
| X1 | "Interactive mode (prompts for each duplicate)" | No prompt; the command acts immediately | `README.md:63-64` vs `src/dedupe/mod.rs:70-76` |
| X2 | "99 tests total, 96+ passing"; 43 unit / 14 integration / 12 property / 11 CLI | 107 distinct, 58 unit / 15 CLI; two test files not listed | `README.md:232-236,373`; section 3.1 |
| X3 | "Integrated official smugmug crate (v0.6) ... OAuth 1.0a", "Stream-based processing" | Raw reqwest with a placeholder Bearer token | `README.md:200,369-372`; `src/storage/smugmug.rs:68-73` |
| X4 | "All tests run offline" | Two SmugMug unit tests attempt real HTTP | `README.md:380`; T4 |
| X5 | Config example with `url`, `user_token`, `destination`, ... | Fields do not exist; loading fails | `README.md:109-118`; C5 |
| X6 | `WUPDEDUP_LOCAL_ROOT_PATH` env var; "CLI > env > .env > config" | Separator bug; CLI defaults override everything | `README.md:78-94,209`; C1, C2 |
| X7 | "Cross-platform: ... Windows" | Unix-only tests; symlink strategy skipped on Windows | `README.md:12`; T9 |
| X8 | "Memory usage: O(1) (streaming)", "writes are batched", "Smart caching" | Collect-all, one txn per file, full re-hash | `README.md:128,254-255`; B2-B4 |
| X9 | "Async I/O for file system traversal" | `walkdir` is synchronous | `README.md:192`; `docs/ARCHITECTURE.md:187` |
| X10 | `object_store` needs OpenSSL; "Add perceptual hashing" implied by the `image_hasher` dependency | `object_store` and `image_hasher` unused (audit finding 1); perceptual hashing NOT implemented | `README.md:403-407,443`; `Cargo.toml:48,53-55`; `docs/upgrade-audit-2026.md:11` |
| X11 | Project tree shows `src/content.rs` and omits `smugmug_mock.rs`, `integration.rs`, `smugmug_mock_test.rs` | `src/content/mod.rs` exists; tree incomplete | `README.md:162-185` |
| X12 | "Rust 1.89+", "Use clippy lints: `#![warn(clippy::all)]`" | Toolchain moving to 1.101 (audit); no such attribute in the code | `README.md:288,499` |
| X13 | ARCHITECTURE: `compare` command, hard-link strategy, "optional byte comparison", "update database", `tokio::fs`, LRU/hash/API caches, Prometheus, a dedupe-algorithm trait | None of these exist | `docs/ARCHITECTURE.md:48,168-175,187-188,221,241-243,254,293` |
| X14 | TESTING.md lists `rstest_reuse`, `mockall`, `test-case`, `wiremock` as the test stack; says CI runs 3 OSes x 3 toolchains + Codecov | Those 4 are unused; CI is stale (section 6) | `docs/TESTING.md:34-40,159-164` |
| X15 | `.gitignore` Godot/Mono/Go leftovers | `.import/`, `export.cfg`, `export_presets.cfg`, `.mono/`, `data_*/` (could hide a real `data_samples/` dir), `*.pprof`, `trace.out`. `.env`, `config.local.toml`, `.criterion/` (`flake.nix:202`), `cobertura.xml` and `tarpaulin-report.html` (`scripts/test_coverage.sh:16`) are NOT ignored. | `.gitignore:1-12` |
| X16 | Project context location | `CLAUDE.md` and `.claude/` are gitignored (`.gitignore:19-20`). Since `2d53a6c` the shared context lives in README (the zero-warnings policy at `README.md:259-272`, the how-tos at `README.md:345-364`). README therefore mixes user docs, contributor policy and a changelog ("Recent Updates (2025-09-07)", `README.md:366-397`). A short committed `CONTRIBUTING.md` (or `AGENTS.md`) would let README shrink to user-facing content. | as cited |
| X17 | `docs/design-diagrams.drawio.svg` | Last touched in the Go era (`67be1e2`); not reviewed for content, likely stale | `git log -- docs/design-diagrams.drawio.svg` |

---

## 6. DX and CI

| # | Sev | Finding | Evidence |
|---|---|---|---|
| E1 | HIGH | **CI is defined but very likely red as written.** It triggers on pushes to `main`/`rust-migration` only (not `modernize-2026`). It uses archived `actions-rs/toolchain@v1` and `checkout@v3`/`cache@v3`. The matrix includes Windows (Unix-only tests, T9) and nightly/beta with `warnings = "deny"` (`Cargo.toml:11-15`), so new lints fail the build. It runs the failing ignored test (section 3.3). Its clippy step lacks `--all-targets`, unlike the flake's. Plus a `cargo install cargo-tarpaulin` on every run and `cargo bench` on shared runners, where the numbers are noise and nothing compares them. | `.github/workflows/test.yml:5-6,19-20,23,26,34,48,62-64,81,84,109` |
| E2 | MED | Two sources of truth. The workflow re-implements checks that `flake.nix` already defines (`checks`: build, clippy, doc, nextest, fmt; `flake.nix:119-126`), instead of running `nix flake check`. The owner's rule is "CI is orchestration only". | as cited |
| E3 | MED | The flake's dev shell sets different `RUSTFLAGS` (`-D unused-imports -D unused-variables`) from the checks (`-D warnings`), so switching between `cargo` in the shell and `nix flake check` invalidates the build cache. The `warnings = "deny"` lint in `Cargo.toml` already covers this, so the env vars are redundant. | `flake.nix:60,205`; `Cargo.toml:12` |
| E4 | LOW | Flake items to check at the toolchain bump (audit T2.1): `darwin.apple_sdk.frameworks.*` is deprecated in recent nixpkgs. `criterion` in `packages` is the nixpkgs C test framework, not the Rust crate. `sqlite` "for redb inspection" does not apply. `CARGO_BUILD_JOBS` is hard-coded to 16. `openssl` is only needed because `reqwest` keeps its default `native-tls` feature (`Cargo.toml:49`); `default-features = false` would let the flake drop OpenSSL. | `flake.nix:45-57,147,164` |
| E5 | LOW | The pre-commit hook is not in the repo: `core.hooksPath` points to a global Nix-store hook. It runs `cargo fmt` and then `git diff --name-only "*.rs" \| xargs git add`, which also stages **unrelated unstaged `.rs` edits**, so partial staging breaks silently. It never fails, so unformatted code can never be "rejected", only rewritten. This belongs to the owner's global config (nixcfg), not this repo, but it affects work here. | `git config core.hooksPath` -> `/nix/store/...-git-hooks/pre-commit` |
| E6 | LOW | `scripts/test_coverage.sh` runs `cargo install` implicitly and is bash-only; the flake could provide `cargo-tarpaulin` or `cargo-llvm-cov` instead. | `scripts/test_coverage.sh:10-13` |
| E7 | LOW | Benchmarks measure `blake3` and redb in isolation, not wupdedup's scan path. `db_benchmark` keeps writing into the same bucket across sizes ("Clear and repopulate" never clears). | `benches/hash_benchmark.rs:5-106`; `benches/db_benchmark.rs:76-83` |
| E8 | CRIT | Repo hygiene on `main`: the Go code base with a tracked `.env` holding SmugMug credentials (summary item 5). `modernize-2026` should reach `main` through a PR, and the credentials must be rotated whatever happens to history. | `git show main:.env` (values not reproduced) |

---

## 7. Ranked proposals

Ranking: first anything that stops data loss or a secret leak, then cheap high-value items, then larger design work. Effort: S under half a day, M 1-3 days, L more than 3 days. Value: H/M/L.

| Rank | Proposal | Effort | Value | Evidence |
|---|---|---|---|---|
| 1 | Rotate the SmugMug API key/secret and user token/secret from `main:.env`. Add `.env`, `config.local.toml`, `.criterion/` and coverage outputs to `.gitignore`, and remove the Godot/Mono/Go lines. Optionally purge `.env` from history before `main` is replaced. | S | H | summary 5; `.gitignore:1-20`; `src/config/mod.rs:96-99` |
| 2 | Make destructive runs opt-in: report-only by default, `--yes` (replacing the no-op `--auto`) required for delete/move/symlink/archive. Implement a real prompt or delete the README "interactive" claim. Non-zero exit on any failed action. | S | H | R4, R12; `src/dedupe/mod.rs:70-76`; `README.md:63-64`; `src/main.rs:331` |
| 3 | Canonicalize scan roots and store absolute keys. Skip non-regular files during scan (`is_file()` on the `lstat` type). Refuse overlapping roots in the same bucket. | S | H | R2, R3; `src/storage/local.rs:69-72`; `src/main.rs:108-112` |
| 4 | A pre-action safety gate in `DedupeEngine`, applied to both the kept file and the duplicate: `symlink_metadata().is_file()`, distinct `(dev, ino)`, then size + mtime unchanged since the scan, then a re-hash that must match. Skip and report on any mismatch. | M | H | R1-R3, R11; `src/dedupe/mod.rs:36-131` |
| 5 | Fix index correctness together with the redb 5 migration (audit T3.6): a bucket-scoped multimap `hash -> (bucket, key)`; read the old value and remove stale index entries in the same transaction; a scan-generation id to prune vanished files; a `meta` table with `schema_version`; read-only open for `stats`/`dedupe`. | M | H | D1-D5; `src/db/mod.rs:9-11,93-155,269-297`; `docs/upgrade-audit-2026.md:13` |
| 6 | Regression tests for proposals 2-5 (stale index, symlink in tree, same file twice, cross-bucket), plus a Symlink-strategy test and an assertion on the archived file. | S | H | T1-T3 |
| 7 | Remove the silent SmugMug mock fallback (return errors). Make SmugMug unit tests network-free (an HTTP fixture, or exercise only the explicit mock). Drop the test that locks in the `Bearer` placeholder. | S | H | `src/storage/smugmug.rs:129-185,270-372`; T4 |
| 8 | Harden actions: atomic symlink (temp link + rename, absolute target); no-replace rename with a counter loop for Move; fail-or-suffix for Archive; an explicit EXDEV copy-verify-unlink fallback; a JSONL action journal for undo. | M | M | R5-R9; `src/dedupe/mod.rs:133-225` |
| 9 | Speed up and clean the test suite: delete the 7 properties that test `std`/`blake3` and the duplicate `tests/integration.rs`; 32 cases for DB properties; `Durability::None` in test DBs; `[profile.dev.package."*"] opt-level = 2`; drop `RUST_TEST_THREADS=1`; fix and un-ignore `prop_scan_reproducible`; move wall-clock assertions into benches; make CLI tests hermetic (`current_dir(tempdir)`, `env_clear`). | M | H | sections 3.2-3.4; `tests/property_tests.rs:209-257`; `flake.nix:199`; `Cargo.toml:86-87` |
| 10 | Fix config layering: clap args as `Option<T>` without defaults, applied only when present; env separator `"__"` (`WUPDEDUP_SMUGMUG__API_KEY`) or explicit `.list_separator`/key mapping; one default DB name; real `Config::load` tests; correct the README examples. | S | M | C1-C5, C7; `src/main.rs:21-28,99-101`; `src/config/mod.rs:91-111` |
| 11 | Use the library from `main.rs` instead of the duplicate `mod` tree. Then remove the `#[allow(dead_code)]` attributes that only existed because of it, and the code that turns out to be truly dead (`find_by_*`, `Scanner` if unused, `init_json`, the profiler stub). | S | M | section 1.5; `src/main.rs:1-7`; `src/lib.rs:1-7` |
| 12 | Remove the 14 unused dependencies (audit T3.0), including `image`/`image_hasher` (perceptual hashing is not implemented) and `object_store`. Move perceptual hashing and cloud backends into a "Roadmap" section. | S | M | `docs/upgrade-audit-2026.md:11,63-72`; `Cargo.toml:48-58` |
| 13 | Replace `.github/workflows/test.yml` with a thin workflow (Linux plus optionally macOS) that runs `nix flake check` with a Nix cache, triggered on PRs to `main` and pushes to any branch. Drop the Windows/nightly matrix and in-CI `cargo bench`. | S | M | E1, E2; `.github/workflows/test.yml:1-109`; `flake.nix:119-126` |
| 14 | Docs refresh: rewrite the false README claims (X1-X12), cut ARCHITECTURE down to what exists plus a short roadmap (X13), fix TESTING.md (X14), move contributor policy and how-tos into a committed `CONTRIBUTING.md`/`AGENTS.md`, and drop the dated "Recent Updates" changelog from README (X16). | S | M | section 5 |
| 15 | Scan pipeline: run the local scan in `spawn_blocking`; walker -> bounded channel -> rayon hashing -> a single writer batching ~1000 entries per transaction; size-first pre-filter (hash only colliding sizes, or keep the full hash as an option); skip unchanged `(size, mtime)` on rescan; one file open per file. | M | M | B1-B5; `src/storage/local.rs:25-109`; `src/content/mod.rs:6-8` |
| 16 | Cross-storage matching: store a `hashes` map per entry and compute MD5 for local files alongside BLAKE3 in one pass, so `(size, md5)` can match SmugMug's `ArchivedMD5`. Group duplicates across buckets explicitly (local-vs-cloud report). | M | H | A2; `src/storage/local.rs:44-60`; `src/storage/smugmug.rs:196` |
| 17 | SmugMug backend decision (plan T6): re-adopt `smugmug` 0.11 (`v2::oauth`, original dimensions, pagination, PascalCase models) rather than finish the raw client; then fix README X3. | M-L | H | section 4; `docs/upgrade-audit-2026.md:12`; commits `634f11a`, `15aac54` |
| 18 | Redesign the storage abstraction: `list() -> Stream<Entry>` returning typed entries (with a `backend` discriminator); an optional `Mutator` capability for delete/move/link; dedupe asks the backend instead of calling `std::fs`; bucket names come from registered strategies, not hard-coded lists. | L | M | A1, A3-A5; `src/storage/mod.rs:14-103`; `src/main.rs:195,366` |
| 19 | Flake cleanup at the toolchain bump: drop the `darwin.apple_sdk` frameworks, the nixpkgs `criterion` and `sqlite`, and the per-shell `RUSTFLAGS`; set `reqwest` `default-features = false` so OpenSSL can go. | S | L | E3, E4; `flake.nix:45-60,147,164,205`; `Cargo.toml:49` |
| 20 | Global pre-commit hook (owner's nixcfg, outside this repo): format only staged files, or run `cargo fmt --check` and fail instead of re-staging every modified `.rs`. | S | L | E5 |

Suggested sequencing: 1 now. Then 2, 3, 6 and 7 as one "safety" PR before anyone runs `dedupe` on real data. Then 4 and 5 alongside the redb major bump already planned in the audit. Then 9-14 as the modernization cleanup. 15-18 are feature work once the base is trustworthy.
