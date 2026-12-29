# Index store options for wupdedup (2026-12)

Decision input for [D1 in the direction doc](direction-decision-2026.md#d1-index-store-redb-5-sqlite-or-stay-on-redb-2). It replaces the short "use SQLite via rusqlite" verdict in the [ecosystem survey](ecosystem-survey-2026.md#sqlite-via-rusqlite) with a concrete build and code picture, a check on pure-Rust SQLite, and a wider survey of the alternatives. Facts were gathered on 2026-12-29 from the crates.io API, the GitHub API, upstream READMEs/changelogs, and the downloaded `libsqlite3-sys` 0.41.0 / `rusqlite` 0.44.0 / `sqlx-sqlite` 0.9.1 crate sources.

Glossary: **KV store** = key-value store, a sorted map on disk with no query language. **Secondary index** = a second lookup structure (for example "all files with size X") that must stay in sync with the main data. **FFI** = calling C/C++ code from Rust. **Amalgamation** = SQLite's whole source shipped as one `sqlite3.c` file. **WAL** = write-ahead log, SQLite's crash-safe journaling mode. **LSM** = log-structured merge tree (write-optimized engine design, as in RocksDB). **MVCC** = multi-version concurrency control (several writers at once). **musl** = a small C library used to build fully static Linux binaries.

## 1. The problem, with a concrete picture

Today `src/db/mod.rs` stores each bucket as a redb table `path -> JSON bytes`, plus three global "index" tables whose keys are strings like `"<hash>:<path>"`:

```
bucket "local":  "/photos/a.jpg" -> {"size":1024,"hash":"ab12..",...}
idx_hash:        "ab12..:/photos/a.jpg" -> "/photos/a.jpg"
                 "ab12..:IMG_001"       -> "IMG_001"        <- SmugMug key, same global table
idx_size:        "1024:/photos/a.jpg"   -> "/photos/a.jpg"  <- decimal string, no range queries
```

Every query is hand-written Rust: `find_duplicates` walks all of `idx_hash`, splits each key at the first `:`, and groups in a `HashMap`. Nothing removes an index entry when a file changes or disappears, and the index is not scoped per bucket. Those two gaps are the CRIT bugs D1 and D2 in [review section 1.3](review-2026.md#13-redb-schema-and-indexes). Each file is also its own fsync'd commit (review B3).

What the next version has to hold and answer, for up to a few million rows:

| Need | Example |
|---|---|
| Per-file facts | source, path (raw bytes), size, mtime, dev/inode, MIME |
| Several hashes per file | BLAKE3 (local), MD5 (local + SmugMug + Drive/S3), SHA1/QuickXor (rclone), xxh3 head+tail pre-hash |
| Grouping | "sizes that occur more than once", then "(size, hash) groups with count > 1", across all sources |
| Incremental rescan | "is (size, mtime, inode) unchanged? then skip hashing" |
| Per-source pruning | "delete rows of source X not seen in scan N" |
| Schema versioning | refuse an old file with "delete and rescan" |
| Plan/apply journal | which action was planned, done, failed; must survive a rescan |

The index part is a rebuildable cache. The journal part is not: it is the record of what `apply` deleted.

## 2. Recommendation (1-2 sentences)

Keep the SQLite recommendation, made concrete: **`rusqlite` 0.44 with the `bundled` feature** (SQLite 3.55.0 compiled from source by the `cc` crate inside `libsqlite3-sys`'s build script, linked statically, no flake changes), behind a small `src/db/` module with one writer thread and batched transactions; keep the journal in a second SQLite file, and keep the schema inside the SQL subset Turso supports so a later move to pure-Rust Turso stays cheap. If "no C in the build" becomes a hard requirement, the fallback is redb 5 with multimap tables, not Turso and not any other engine surveyed here.

## 3. How SQLite would actually be implemented

### 3.1 Which crate

| Crate | What it is | Verdict |
|---|---|---|
| [rusqlite](https://github.com/rusqlite/rusqlite) 0.44.0 (2026-12-10), 4.6k stars, ~97M recent downloads | Thin, synchronous, safe wrapper over the SQLite C API | **Use this** |
| [sqlx](https://github.com/transact-rs/sqlx) 0.9.1 (2026-11-18; repo moved to the `transact-rs` org) | Async multi-database driver; SQLite runs on a background worker thread per connection; compile-time checked `query!` macros | Not needed. Async adds nothing for a local file, and the checked macros need a live `DATABASE_URL` or a committed `.sqlx/` offline cache inside the crane build. It uses the same `libsqlite3-sys` underneath, so the C story is identical |
| [diesel](https://github.com/diesel-rs/diesel) 2.4.1, [sea-orm](https://github.com/SeaQL/sea-orm) 2.0.4, [toasty](https://github.com/tokio-rs/toasty) 0.12 | ORMs | Overkill for ~6 tables and ~10 queries; same C library underneath |
| [sqlite](https://github.com/stainless-steel/sqlite) 0.37.4 | Smaller alternative wrapper | Fewer users, fewer features; no reason over rusqlite |
| [turso](https://github.com/tursodatabase/turso) 0.8.4 | Pure-Rust rewrite (section 4) | Watch; not yet |

rusqlite gives: `Connection`, prepared statement cache (`prepare_cached`), `Transaction`, typed row mapping, `pragma_update`, and an optional `jiff` feature that maps `jiff` timestamps directly (the project already uses jiff).

### 3.2 Exact Cargo change

```toml
# remove: redb = "2.2"
rusqlite = { version = "0.44", features = ["bundled", "jiff"] }
```

That is the whole dependency change. `bundled` enables `libsqlite3-sys/bundled` (which pulls in the `cc` build dependency) plus rusqlite's `modern_sqlite`. No migration crate is needed: with "delete and rescan" the version check is `PRAGMA user_version` and a few lines of code. ([rusqlite_migration](https://github.com/cljoly/rusqlite_migration) 2.9.0 exists if the journal file ever needs real migrations.)

### 3.3 Where the C library enters the build

```
cargo build
 ├─ wupdedup (Rust)
 ├─ rusqlite (Rust, safe API)
 └─ LIBSQLITE3-SYS (Rust FFI declarations + build.rs)   <- the C enters here
     ├─ feature "bundled":  build.rs -> cc::Build -> compiles vendored sqlite3/sqlite3.c (3.55.0)
     │                      -> libsqlite3.a in OUT_DIR -> linked STATICALLY into the wupdedup binary
     └─ no "bundled":       build.rs -> pkg-config probe for sqlite3 >= 3.45.3
                            (or SQLITE3_LIB_DIR / LIBSQLITE3_SYS_USE_PKG_CONFIG=1)
                            -> links the system libsqlite3.so DYNAMICALLY (SQLITE3_STATIC=1 for a .a)
```

Verified in the [libsqlite3-sys 0.41.0 build.rs](https://github.com/rusqlite/rusqlite/blob/master/libsqlite3-sys/build.rs): the bundled path calls `cc::Build::new().file("sqlite3/sqlite3.c")` with flags such as `SQLITE_CORE`, `SQLITE_THREADSAFE=1`, `SQLITE_ENABLE_FTS5`, `SQLITE_ENABLE_JSON1`, `SQLITE_ENABLE_STAT4`, `SQLITE_DEFAULT_FOREIGN_KEYS=1`, and uses prebuilt Rust bindings, so no `bindgen`/libclang is needed. Extra defines can be passed with `LIBSQLITE3_FLAGS`.

Cost measured on this machine (gcc from the Nix profile, the vendored 276,609-line `sqlite3.c`): **9 s at `-O0`** (dev profile) and **76 s at `-O3`** (release profile, single core; it runs in parallel with other crates), producing about **1.8 MB of object code** before LTO and dead-code removal.

Two honest observations:

- **The build already compiles C today.** `Cargo.lock` contains `aws-lc-sys` (C, via reqwest 0.13's rustls/aws-lc-rs), `ring` and `blake3` (C/assembly SIMD via `cc`). So wupdedup is not a pure-Rust build now, and SQLite does not add a new kind of requirement, only one more C file.
- **Bundled vs Nix's sqlite:** bundled pins the exact SQLite version in `Cargo.lock` (reproducible, same on every OS, statically linked, nothing to ship). Linking `pkgs.sqlite` saves the 76 s but couples the binary to a store path, ties the SQLite version to the nixpkgs pin, and breaks `cargo build` outside Nix unless the system has sqlite3 >= 3.45.3. Bundled is the better default.

### 3.4 What it means for the Nix flake, cross builds and static binaries

| Situation | Bundled (recommended) | System sqlite via pkg-config |
|---|---|---|
| Current crane flake | **No change.** `stdenv` already gives crane a C compiler (it is how `aws-lc-sys` builds now). `buildDepsOnly` caches the compiled SQLite, so the 76 s is paid only when `Cargo.lock` changes | Add `nativeBuildInputs = [ pkgs.pkg-config ]`, `buildInputs = [ pkgs.sqlite ]`, set `LIBSQLITE3_SYS_USE_PKG_CONFIG = "1"`. Runtime RUNPATH relies on the existing `-C linker-features=-lld` workaround |
| devShell | No change; drop the `sqlite` package that the review (E4) flagged as unused, or keep it for the `sqlite3` CLI, which now becomes genuinely useful for inspecting the index | Same inputs as above |
| Cross-compiling (for example aarch64) | `cc` picks `CC_<target>` / `TARGET_CC`; Nix `pkgsCross.<x>.stdenv` or `crane` with a cross toolchain provides it. Same requirement `aws-lc-sys` and `ring` already impose | Need the target's sqlite in `buildInputs` and a pkg-config wrapper for the target |
| Fully static Linux binary | Works on `x86_64-unknown-linux-musl` with a musl C compiler (`pkgsStatic` / `pkgsCross.musl64`). SQLite is already a `.a`, so nothing extra | Needs `SQLITE3_STATIC=1` and a static `libsqlite3.a` (`pkgsStatic.sqlite`) |
| macOS / Windows | Works with the platform C compiler | macOS ships a system sqlite; Windows needs vcpkg |
| wasm (not a goal) | rusqlite 0.44 has a `sqlite-wasm-rs` path for `wasm32-unknown-unknown` | n/a |

### 3.5 Schema sketch

```sql
PRAGMA application_id = 0x77757064;   -- 'wupd', identifies the file
PRAGMA user_version  = 1;             -- bump = "delete and rescan"
PRAGMA journal_mode  = WAL;           -- crash-safe, readers do not block the writer
PRAGMA synchronous   = NORMAL;        -- safe with WAL; FULL for the journal file
PRAGMA foreign_keys  = ON;

CREATE TABLE sources (
  id        INTEGER PRIMARY KEY,
  kind      TEXT NOT NULL,              -- 'local' | 'smugmug' | 'rclone' | 'takeout'
  name      TEXT NOT NULL UNIQUE,       -- user-facing bucket name
  root      TEXT NOT NULL,              -- dir, rclone remote, SmugMug user
  last_scan INTEGER
) STRICT;

CREATE TABLE scans (
  id         INTEGER PRIMARY KEY,
  source_id  INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  started_at TEXT NOT NULL, finished_at TEXT,
  status     TEXT NOT NULL              -- 'running' | 'complete' | 'aborted'
) STRICT;

CREATE TABLE files (
  id        INTEGER PRIMARY KEY,
  source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  path      BLOB NOT NULL,              -- raw OsStr bytes / object key (fixes review D6)
  size      INTEGER NOT NULL,
  mtime_ns  INTEGER, dev INTEGER, inode INTEGER,
  mime      TEXT,
  seen_scan INTEGER NOT NULL,           -- last scan that saw it (pruning, fixes D2)
  UNIQUE (source_id, path)
) STRICT;
CREATE INDEX files_size ON files(size);

CREATE TABLE hashes (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  algo    TEXT NOT NULL,                -- 'blake3' | 'md5' | 'sha1' | 'quickxor' | 'xxh3_ht64k'
  value   BLOB NOT NULL,
  PRIMARY KEY (file_id, algo)
) STRICT;                               -- rowid table on purpose: Turso rejects indexes on WITHOUT ROWID
CREATE INDEX hashes_value ON hashes(algo, value);
```

Journal, in a second file `wupdedup-plans.db` (opened with `ATTACH` when a query needs both), so "delete and rescan" of the cache never touches the history:

```sql
CREATE TABLE plans   (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, params TEXT NOT NULL, status TEXT NOT NULL) STRICT;
CREATE TABLE actions (
  id INTEGER PRIMARY KEY, plan_id INTEGER NOT NULL REFERENCES plans(id), seq INTEGER NOT NULL,
  op TEXT NOT NULL,                     -- 'delete' | 'hardlink' | 'reflink' | 'symlink' | 'report'
  source TEXT NOT NULL, path BLOB NOT NULL, keep_source TEXT, keep_path BLOB,
  expect_size INTEGER NOT NULL, expect_hash BLOB NOT NULL,  -- re-checked right before acting (D2 safety gate)
  state TEXT NOT NULL DEFAULT 'pending', done_at TEXT, error TEXT
) STRICT;
```

The journal copies paths and expected hashes instead of pointing at `files.id`, because file ids disappear on a rescan.

The queries that replace today's Rust loops:

```sql
-- sizes worth hashing (stage 1 of size -> pre-hash -> BLAKE3)
SELECT f.id FROM files f
WHERE f.size IN (SELECT size FROM files GROUP BY size HAVING count(*) > 1)
  AND NOT EXISTS (SELECT 1 FROM hashes h WHERE h.file_id = f.id AND h.algo = 'blake3');

-- duplicate groups across all sources
SELECT f.size, h.value, count(*) AS n
FROM files f JOIN hashes h ON h.file_id = f.id AND h.algo = ?1
GROUP BY f.size, h.value HAVING n > 1;

-- prune vanished files of one source after a complete scan
DELETE FROM files WHERE source_id = ?1 AND seen_scan < ?2;
```

### 3.6 Module layout replacing `src/db/mod.rs`

```
src/db/
 ├─ mod.rs        ──► Index::open(path, Mode::ReadWrite | ReadOnly), pragmas, user_version check
 │                    (ReadOnly never creates a file: fixes review D5)
 ├─ schema.sql    ──► the CREATE statements above, include_str!'d
 ├─ writer.rs     ──► one writer thread: receives FileRow/HashRow over a channel,
 │                    commits every ~10k rows or 1 s (fixes B3: no fsync per file)
 ├─ sources.rs    ──► upsert_source, begin_scan -> ScanId, finish_scan (prune + mark complete)
 ├─ lookup.rs     ──► unchanged(source, path, size, mtime, inode) -> Option<FileId> (skip re-hash)
 ├─ query.rs      ──► size_collisions_needing_hash, duplicate_groups(algo), stats per source
 ├─ journal.rs    ──► plans/actions in the second file: create_plan, next_pending, mark_done/failed
 └─ tests.rs      ──► in-memory DBs (Connection::open_in_memory), no fsync, fast proptests
```

`rusqlite::Connection` is `Send` but not `Sync`, so the pattern is one writer connection owned by `writer.rs` and short-lived read connections per command; tokio code calls in via `spawn_blocking`. The `Bucket` type and `FileMetadata` go away; storage strategies send rows to the writer instead of calling `put_with_indexes`. Expected size: about the same 600 lines including tests, with most of it SQL and tests rather than index maintenance.

## 4. Is there a pure-Rust SQLite?

**Yes: Turso (formerly Limbo), and it is not ready to be the only copy of anything as of 2026-12.**

| Fact | Value |
|---|---|
| Crate | [`turso`](https://crates.io/crates/turso) 0.8.4 stable; 0.9.0-pre.12 published 2026-12-29; ~1.4M recent downloads. The old `limbo` crate is dead (0.0.22, 2025-06) |
| Repo | [tursodatabase/turso](https://github.com/tursodatabase/turso), 25.7k stars, pushed daily, **~2,430 open issues** |
| Owner | Turso, [acquired by Supabase in Oct 2026](https://en.wikipedia.org/wiki/Glauber_Costa) |
| Own status wording | "Turso powers production applications today at multiple organizations" but "we have not yet reached 1.0"; until then "keep independent backups" ([README FAQ](https://github.com/tursodatabase/turso)). The sibling [libsql README](https://github.com/tursodatabase/libsql) still says "Turso is currently in beta". The [1.0 milestone](https://github.com/tursodatabase/turso/milestone/2) still has open items such as ANALYZE and "default returning order is different from SQLite" |
| File compatibility | Reads and writes the SQLite file format; tracks SQLite 3.50.4; "we are not at 100% yet" ([COMPAT.md](https://github.com/tursodatabase/turso/blob/main/COMPAT.md)). WAL only (no rollback journal). Mixing SQLite and Turso processes on one file is not supported |
| Features this schema needs | CREATE INDEX, GROUP BY/HAVING, CTEs, UPSERT, STRICT, ATTACH, `user_version`, savepoints: supported. WITHOUT ROWID: experimental and insert-only (hence the schema above avoids it). Triggers, foreign keys, window functions: partial. In-place VACUUM: experimental |
| API | Async only (`Builder::new_local(..).build().await`, `conn.query(..).await`); different from rusqlite, so a swap rewrites `src/db/` but keeps the SQL and the data file |
| Direction | Also building an experimental Postgres front end ([The Register, 2026-07](https://www.theregister.com/databases/2026/07/29/after-rewriting-sqlite-in-rust-turso-turns-its-sights-on-postgres/5279835)); scope is widening, not narrowing |

Why not now: the index is a cache, so Turso bugs there would only cost a rescan, but the plan/apply journal is the one thing in this project that must not be lost or misread, and Turso itself asks users to keep independent backups until 1.0. An async-only API, weekly pre-releases and a fast-moving SQL subset also mean ongoing churn in exactly the module we want to stop touching.

Other "SQLite in Rust" options checked: [libsql](https://github.com/tursodatabase/libsql) (crate 0.10.1, 2026-12-29) is a C fork of SQLite with Rust bindings, so it does not remove C and its own README points new users to Turso. [GlueSQL](https://github.com/gluesql/gluesql) and [Stoolap](https://github.com/stoolap/stoolap) are pure-Rust SQL engines but not SQLite-compatible (section 5).

## 5. Broad survey of the alternatives

Stars, last push and open issues from the GitHub API, versions and downloads from crates.io, all on 2026-12-29. "Fit" is for this workload: one user, a few million rows, group-by queries, a journal.

### 5.1 Comparison table

| Option | Language | Latest (date) | Stars / maintainers | Query model | Secondary indexes | Crash safety | Fit |
|---|---|---|---|---|---|---|---|
| **SQLite via rusqlite** | C via FFI (bundled, static) | 0.44.0 / SQLite 3.55.0 (2026-12-10) | 4.6k; SQLite core team + active Rust maintainers | SQL | Yes, declarative | WAL, decades of testing | **Best** |
| redb 5 | Pure Rust | 5.0.1 (2026-12-02) | 5.1k; essentially 1 author (1,812 of ~2k commits) | KV + multimap tables | Hand-maintained (multimap helps) | Crash-safe by default, savepoints | Good fallback |
| redb 2 (stay) | Pure Rust | 2.6.4 (2026-10) | same | KV | Hand-maintained | yes | No: every fix done twice |
| Turso | Pure Rust | 0.8.4 / 0.9.0-pre.12 (2026-12-29) | 25.7k; company team | SQL (SQLite dialect) | Yes | Pre-1.0, "keep backups" | Watch; re-check at 1.0 |
| fjall 3 | Pure Rust | 3.1.13 (2026-10-25) | 2.5k; 1 main author | KV (LSM, keyspaces) | Hand-maintained | Journal, configurable | No gain over redb |
| sled | Pure Rust | 0.34.7; 1.0.0-alpha.124 (2024-10) | 9.2k; stalled | KV | Hand-maintained | Format unstable | No |
| native_db | Pure Rust (on redb) | 0.8.2 (2025-07-08) | 724; only bot commits since 2025-10, still on redb 3 | Typed KV, derive macros | Yes, derived | redb's | No: stale wrapper |
| GlueSQL | Pure Rust (on redb etc.) | 0.21.0 (2026-11-24) | 3.2k; small team | SQL (own dialect) | Yes (CREATE INDEX on redb storage) | redb's | Interesting, but young planner, own format upgrades |
| Stoolap | Pure Rust | 0.5.2 (2026-12-07) | 1.3k; repo created 2025-12, one author with 1,304 of ~1,320 commits | SQL (HTAP, MVCC) | Yes | WAL + volumes | Too new |
| heed (LMDB) | C via FFI | 0.23.1 (2026-10-26) | 0.9k; Meilisearch | KV | Hand-maintained | Copy-on-write, very robust | No: C and no SQL |
| rocksdb | C++ via FFI | 0.25.0 (2026-08-16) | 2.2k | KV (LSM) | Hand-maintained | WAL | No: heavy C++ build, no SQL |
| sanakirja | Pure Rust | 1.4.3; 2.0.0-beta.3 (2026-07) | Pijul project, 1 main author | KV (copy-on-write B-trees) | Hand-maintained | Yes | No: niche, beta 2.0 |
| persy | Pure Rust | 1.8.1 (2026-06-30) | GitLab, 1 main author; MPL-2.0 | KV + named indexes | Yes (built-in index API) | Yes | No: small community |
| jammdb | Pure Rust | 0.11.0 (2023-11-04) | 281; inactive | KV (BoltDB clone) | No | Yes | No: abandoned |
| canopydb | Pure Rust | 0.2.5 (2025-11-22) | 161; 1 author | KV | No | Yes | No: experimental |
| PoloDB | Rust on RocksDB (C++) | 5.3.0 (2026-07-26) | 1.3k | Documents (Mongo-like) | Yes | RocksDB's | No: v5 moved to RocksDB, so C++ anyway |
| SurrealDB embedded | Rust (SurrealKV or RocksDB) | 4.1.5 (2026-12-23) | 33.5k; company; BSL-1.1 core | SurrealQL (multi-model) | Yes | yes | No: huge dependency, non-OSI license |
| SurrealKV | Pure Rust | 1.4.0 (2026-11-11) | 669 | Versioned KV (LSM) | No | yes | No: KV only |
| DuckDB (duckdb-rs) | C++ via FFI | 1.20001.0 = DuckDB 2.0.1 LTS (2026-11-20) | 1.0k (binding) | SQL, columnar | Yes (ART) but OLAP-oriented | WAL, single writer | Analytics add-on only |
| libsql | C fork via FFI | 0.10.1 (2026-12-29) | 17.5k | SQL (SQLite) | Yes | SQLite's | No: same C, smaller user base than upstream SQLite |

### 5.2 Why each rejected option was rejected

- **redb 5 (pure Rust, the strongest runner-up).** It would work: `MultimapTableDefinition<u64 /*size*/, u64 /*file_id*/>`, `<(&str,&[u8]) /*algo,hash*/, u64>` and a `meta` table fix D1-D4, and it is crash-safe and fast. But every query in section 3.5 becomes hand-written iteration, every write must update 3-5 index tables correctly in the same transaction (missing that is exactly how today's CRIT bugs happened), there is no tool to open the file and ask an ad-hoc question, and redb shipped three file-format/encoding majors in 16 months (3.0 2025-08, 4.0 2026-04, 5.0 2026-11; [changelog](https://github.com/cberner/redb/blob/master/CHANGELOG.md)). "Delete and rescan" absorbs that for the cache but not for the journal. Bus factor is one author. Pick it only if pure Rust becomes a hard rule.
- **Stay on redb 2.** No work today, but the index fixes would be written twice, and 2.x is a maintenance line.
- **Turso.** See section 4: right idea, pre-1.0 now. The recommended schema keeps the door open.
- **fjall 3.** A well-run LSM engine for write-heavy, large data with compression and key-value separation. It has the same "no query language, hand-maintained indexes" problem as redb, plus compaction tuning, and the workload here is read-mostly and small. ([fjall 3 announcement](https://fjall-rs.github.io/post/fjall-3/))
- **sled.** No release since the 1.0 alpha of 2024-10; on-disk format not stable. fclones' sled cache is one reason the survey advised against depending on fclones.
- **native_db.** Would solve hand-written indexes with derive macros, but the repo has had only dependency-bot commits since 2025-10 and still pins redb 3, two majors behind.
- **GlueSQL.** Pure-Rust SQL with `CREATE INDEX` on a redb backend is the closest "pure Rust with SQL" option. Rejected because its query planner and storage format are young (its own docs require migrating v1-v4 database files and warn that older releases cannot open upgraded ones), its SQL dialect is its own, no external tool can open the file, and it inherits redb's single-author risk underneath. ([redb storage docs](https://gluesql.org/docs/0.21.0/storages/supported-storages/redb-storage/))
- **Stoolap.** Ambitious pure-Rust embedded SQL engine with MVCC and columnar storage, but the repo is about one year old and almost entirely one author's work. Revisit in 2027.
- **heed / LMDB.** Rock-solid copy-on-write storage used by Meilisearch, but it is C via FFI (so it does not win the "pure Rust" argument either), it needs a pre-sized memory map, and it is still KV with hand-made indexes.
- **rocksdb.** C++; the bundled build of `librocksdb-sys` takes minutes and adds megabytes, for an LSM engine tuned for workloads 1000x this size. No SQL.
- **sanakirja, persy, jammdb, canopydb.** Small, mostly single-maintainer KV engines. persy is the only one with built-in indexes, but its community is tiny and it is MPL-2.0. jammdb is abandoned (last release 2023-11).
- **PoloDB.** A document store whose v5 [moved to RocksDB](https://github.com/PoloDB/PoloDB) as its storage backend, so it brings the C++ build without SQL's tooling.
- **SurrealDB embedded / SurrealKV.** SurrealDB is a full multi-model database with a large dependency tree and a BSL-1.1 (not OSI open source) core license; far too much for a local cache. SurrealKV alone is just another KV engine.
- **DuckDB.** The right tool for heavy analytics (folder-overlap self-joins), and it can `ATTACH` a SQLite file directly. As the live index it is wrong: columnar, single-writer, optimized for scans not point updates, and a large C++ build. Keep it as an optional `report` add-on, as the survey said.
- **libsql.** A SQLite fork with extra features for Turso's cloud; same C, smaller audience, and its owner now steers users to Turso.

## 6. Before / after

| Aspect | Before (redb 2) | After (rusqlite bundled) |
|---|---|---|
| Storage | One table per bucket, JSON values, 3 global string-keyed index tables | `sources`, `scans`, `files`, `hashes` tables with declared indexes |
| Duplicate query | Rust loop over all of `idx_hash`, split at `:` | One `GROUP BY ... HAVING count(*) > 1` |
| Index correctness | Never pruned, not per bucket (CRIT D1, D2) | Indexes maintained by the engine; `ON DELETE CASCADE`; `seen_scan` pruning |
| Writes | One fsync per file | Batched commits from one writer thread |
| Hashes | One `hash` string | Any number per file (`algo`, `value`) |
| Inspection | None | `sqlite3 wupdedup.db`, any SQLite GUI, DuckDB `ATTACH` |
| Versioning | None | `user_version` + `application_id`; mismatch -> "delete and rescan" |
| Journal | None | Separate SQLite file, survives cache rebuilds |
| Build | Pure-Rust DB (but C already present via aws-lc-sys, ring, blake3) | +1 C file, 9 s dev / 76 s release compile, cached by crane; no flake change |

## 7. Consequences and blast radius

- `src/db/mod.rs` and its tests are replaced; `src/storage/{local,smugmug,smugmug_mock}.rs` and the three `main.rs` commands change from `Bucket::put_with_indexes` / `find_duplicates` to the writer channel and `query.rs`. `benches/db_benchmark.rs` and the DB proptests are rewritten (and get faster with in-memory DBs).
- Existing `wupdedup.db` files are discarded; users rescan once. The new file refuses to open with a clear message if its `user_version` or `application_id` does not match.
- Release builds gain about 76 s of single-core C compile on a cold cache (hidden by parallelism and crane's dependency cache) and roughly 1-1.5 MB of binary.
- The SQLite version is pinned by `Cargo.lock`; security updates arrive as `rusqlite`/`libsqlite3-sys` bumps (dependabot/renovate), not via nixpkgs.
- Later swap to Turso: rewrite `src/db/` against its async API, keep SQL and data files. Avoiding WITHOUT ROWID and exotic window functions keeps that path open.

## 8. Not in scope

- The plan/apply command design itself (D3); only the journal's storage is covered here.
- The hashing pipeline (size -> xxh3 head+tail -> BLAKE3 + MD5) and cloud sources (D4); the schema just has room for them.
- DuckDB analytics and perceptual-hash/vector storage (D5).
- Benchmarks of SQLite vs redb on real data: at a few million rows both are far faster than disk and network I/O, so speed is not the deciding factor. Worth a quick check after the rewrite, not before.
- Encryption at rest, multi-user or multi-process access, sync.

## 9. The question

**D1 index store: which engine replaces redb 2?**

1. **(Recommended) SQLite via `rusqlite` 0.44, `bundled`** - declarative indexes and `GROUP BY` replace the code that caused the CRIT bugs, the file is inspectable with standard tools, no flake change, and the C it adds is the same kind the build already compiles.
2. **redb 5 with multimap tables** - pure-Rust database layer, fine performance, but hand-maintained indexes, no query tool, a one-author project with three format breaks in 16 months.
3. **Turso (pure-Rust SQLite) now** - SQL plus pure Rust, but pre-1.0 with ~2.4k open issues and its own advice to keep independent backups; not yet suitable for the apply journal.
4. **Stay on redb 2 for now** - zero work today; every index fix gets done twice.

## Sources

- crates.io API (`https://crates.io/api/v1/crates/<name>`) and GitHub API (`repos/<owner>/<repo>`), queried 2026-12-29
- rusqlite: https://github.com/rusqlite/rusqlite ; libsqlite3-sys build script: https://github.com/rusqlite/rusqlite/blob/master/libsqlite3-sys/build.rs (inspected from the 0.41.0 crate tarball, vendored SQLite 3.55.0)
- sqlx: https://github.com/transact-rs/sqlx (sqlx-sqlite 0.9.1 features: `bundled`, `unbundled`)
- Turso: https://github.com/tursodatabase/turso , https://github.com/tursodatabase/turso/blob/main/COMPAT.md , https://github.com/tursodatabase/turso/milestone/2 , https://www.theregister.com/databases/2026/07/29/after-rewriting-sqlite-in-rust-turso-turns-its-sights-on-postgres/5279835 , https://thenewstack.io/why-we-created-turso-a-rust-based-rewrite-of-sqlite/ , https://en.wikipedia.org/wiki/Glauber_Costa (Supabase acquisition, 2026-10)
- libsql: https://github.com/tursodatabase/libsql
- redb: https://github.com/cberner/redb , https://github.com/cberner/redb/blob/master/CHANGELOG.md
- fjall: https://github.com/fjall-rs/fjall , https://fjall-rs.github.io/post/fjall-3/
- sled: https://github.com/spacejam/sled
- native_db: https://github.com/vincent-herlemont/native_db
- GlueSQL: https://github.com/gluesql/gluesql , https://gluesql.org/docs/0.21.0/storages/supported-storages/redb-storage/
- Stoolap: https://github.com/stoolap/stoolap
- heed: https://github.com/meilisearch/heed
- rust-rocksdb: https://github.com/rust-rocksdb/rust-rocksdb
- sanakirja: https://nest.pijul.com/pijul/sanakirja
- persy: https://gitlab.com/persy/persy
- jammdb: https://github.com/pjtatlow/jammdb
- canopydb: https://github.com/arthurprs/canopydb
- PoloDB: https://github.com/PoloDB/PoloDB
- SurrealDB / SurrealKV: https://github.com/surrealdb/surrealdb , https://github.com/surrealdb/surrealkv
- DuckDB: https://github.com/duckdb/duckdb-rs , https://duckdb.org/2026/11/20/announcing-duckdb-201
- Local measurement: `cc -O0` / `cc -O3` of the vendored `sqlite3.c` on this host (9 s / 76 s, 1.8 MB text)
