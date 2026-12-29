# Upgrade audit (2026-12-28)

The project was idle from 2025-09-30 until now. This is the inventory behind plan 001 T2 (toolchain and flake) and T3 (crates). Sources: `Cargo.toml`, `flake.lock`, the crates.io API, upstream changelogs, static.rust-lang.org, `cargo outdated`/`cargo audit` (see "Tool output" below) and `rg` over `src/`, `tests/` and `benches/`.

## Baseline

Re-baselined 2026-12-29 on `modernize-2026` at 4d81be2 (Rust 1.89.0 from the pinned flake): `nix develop -c cargo test` passes, **164 passed, 0 failed, 1 ignored** across 8 test binaries (exit 0). Property tests take ~190 s in debug. The ignored test is `prop_scan_reproducible` (see `docs/review-2026.md`: it would fail if run, because it puts its DB inside the scanned folder).

Note: `Cargo.toml` declares minimum versions (e.g. tokio 1.41, redb 2.2); `Cargo.lock` is newer (tokio 1.47.1, redb 2.6.3, reqwest 0.12.23). The tables below use the declared versions; the `cargo outdated` output under "Tool output" shows the locked ones.

## Headline findings

1. **14 declared dependencies are never used.** `rg` finds no reference to them in `src/`, `tests/` or `benches/`. Removing them is the cheapest and safest "upgrade": fewer bumps, less compile time and disk, smaller advisory surface. Unused: `object_store`, `backoff`, `fastcdc`, `image`, `image_hasher`, `url`, `futures`, `indicatif`, `thiserror`, `bytes`, `smugmug` (dependencies); `rstest_reuse`, `mockall`, `test-case`, `wiremock` (dev-dependencies).
2. **The `smugmug` crate stopped being used by accident.** Commit `634f11a` (2025-09-06) moved SmugMug onto `smugmug::v2::{Client, Creds, Node, ...}` for OAuth 1.0a. Hours later, `15aac54` ("zero warnings policy") rewrote `src/storage/smugmug.rs` back to a hand-rolled `reqwest` client. README/docs still describe the crate integration. Upstream `smugmug` 0.9 (2026-11) added `v2::oauth` login helpers and `Image::original_width/original_height`, which close two known gaps (manual OAuth, missing dimensions). Re-adopting it at 0.11 is a design decision for T6, not a mechanical bump.
3. **redb 2.2 -> 5.0 is three majors and one file-format change.** Our schema is only `TableDefinition<&str, &[u8]>` and `<&str, &str>` (`src/db/mod.rs:9-11,58`), so none of the 3.0/5.0 encoding changes (variable-width tuples, `Option<&str>`) touch us. What does: redb 3 dropped the v2 file format (migrate with `Database::upgrade()` from redb 2.6), and 5.0 changed `range()` to take a `KeyRange` and removed `ReadOnlyTable::get/range` inherents. The index is a cache rebuilt by `wupdedup scan`, so the cheapest migration is "delete and re-scan", documented, plus a clear error when an old file is opened.
4. **Rust 1.89 -> 1.101** (stable, 2026-12-22). nixpkgs is pinned to 2025-09-02, fenix 2025-09-06, crane 2025-09-06 (crane latest release v0.24.0, 2026-08-21). Several crate majors now need a newer MSRV (rstest 0.29 needs 1.85), so T2 must land before T3.
5. **walkdir 3 is a TOCTOU-hardening rewrite** (openat/fstatat relative to parent fds; it no longer follows symlinks swapped in mid-walk). Directly relevant to a tool that deletes and moves files. The top-level API is "mostly" unchanged.

## Toolchain and flake inputs

| Component | Current | Latest | Notes | Risk | Order |
|---|---|---|---|---|---|
| Rust (fenix stable) | 1.89.0 (2025-08-04) | 1.101.0 (2026-12-22) | New lints likely; `warnings = "deny"` turns them into errors | M | T2.1 |
| nixpkgs (nixos-unstable) | 2025-09-02 | head 2026-12-26 | OpenSSL and tool versions move | L | T2.1 |
| fenix | 2025-09-06 | head 2026-12-28 | | L | T2.1 |
| crane | 2025-09-06 | v0.24.0 (2026-08-21) | Check `buildDepsOnly`/`devShell` API changes | L | T2.1 |
| flake-utils | 2024-11-13 | (stable, little change) | Consider dropping for a plain `forAllSystems` | L | T2.2 (optional) |
| Edition | 2021 | 2024 | `cargo fix --edition`, separate commit, keep only if green | M | T2.3 |

## Crates actually used

| Crate | Current | Latest | Class | Breaking notes | Call sites | Risk | Order |
|---|---|---|---|---|---|---|---|
| tokio | 1.41 | 1.55.1 | compatible | none | many | L | T3.1 (`cargo update`) |
| async-trait | 0.1 | 0.1.95 | compatible | native async fn in traits exists since 1.75; dyn dispatch still needs it | `src/storage/*` (4 files) | L | T3.1 |
| anyhow | 1.0 | 1.0.105 | compatible | | many | L | T3.1 |
| serde / serde_json | 1.0 | 1.0.230 / 1.0.157 | compatible | | many | L | T3.1 |
| tracing / tracing-subscriber | 0.1 / 0.3 | 0.1.45 / 0.3.24 | compatible | | `src/logging.rs` | L | T3.1 |
| clap | 4.5 | 4.6.10 | compatible | | `src/main.rs` | L | T3.1 |
| rayon | 1.10 | 1.12.0 | compatible | | `src/storage/local.rs` | L | T3.1 |
| blake3 | 1.5 | 1.8.9 | compatible | | hashing | L | T3.1 |
| chrono | 0.4 | 0.4.46 | compatible | **unmaintained (RUSTSEC-2026-0543)**; replace with `jiff` in its own commit after T3.1 | 2 files | L | T3.1 |
| dotenvy | 0.15 | 0.15.7 (2023) | compatible | stale but stable | `src/config/mod.rs` | L | T3.1 |
| reqwest | 0.12 | 0.13.6 | **major** | `rustls-tls` feature renamed `rustls` (now default, aws-lc provider); `query`/`form` became opt-in features | `src/storage/smugmug.rs` | L | T3.2 |
| config | 0.14 | 0.15.27 | **major** | `ConfigError` non-exhaustive; 0.14 case-insensitivity reverted (uppercase keys work again); deprecated fns removed | `src/config/mod.rs` | M (env-var key casing) | T3.3 |
| infer | 0.16 | 0.22.0 | **major** (0.x) | no changelog; API is `infer::get` only | `src/content/mod.rs:14` | L | T3.4 |
| walkdir | 2.5 | 3.1.1 | **major** | full rewrite for TOCTOU safety; top-level API mostly the same; new `cursor` API | `src/storage/local.rs` | M | T3.5 |
| redb | 2.2 | 5.0.1 | **major x3** | v2 file format dropped in 3.0; 5.0 `range()` takes `KeyRange`, `ReadOnlyTable` inherents removed, `Entry` lifetimes | `src/db/mod.rs` (whole module) | M (code) / L (data: rebuildable) | T3.6 |

## Dev-dependencies actually used

| Crate | Current | Latest | Class | Breaking notes | Call sites | Risk | Order |
|---|---|---|---|---|---|---|---|
| tempfile | 3.14 | 3.27.0 | compatible | | 14 files | L | T3.1 |
| pretty_assertions | 1.4 | 1.4.1 | compatible | | 1 | L | T3.1 |
| proptest | 1.5 | 1.12.0 | compatible | | `tests/property_tests.rs` | L | T3.1 |
| once_cell | 1.20 | 1.21.4 | compatible | `std::sync::LazyLock` (1.80) can replace it | 1 | L | T3.1, or drop |
| assert_cmd / predicates | 2.0 / 3.1 | 2.2.2 / 3.1.4 | compatible | | 1 | L | T3.1 |
| criterion | 0.5 | 0.8.2 | **major** | `criterion::black_box` -> `std::hint::black_box`; MSRV 1.80 | `benches/*.rs` | L | T3.7 |
| rstest | 0.23 | 0.29.1 | **major** | MSRV 1.85 | `tests/integration_test.rs` | L | T3.7 |
| serial_test | 3.1 | 4.0.1 | **major** | changelog not found; one `#[serial]` use | `tests/integration_test.rs:187` | L | T3.7 |

## Unused dependencies (remove, do not upgrade)

| Crate | Declared | Latest | Why it was probably added | Action |
|---|---|---|---|---|
| object_store | 0.11 (aws, gcp, azure) | 0.14.3 | future S3/GCS/Azure backends | remove (largest compile-time and disk cost of the set) |
| smugmug | 0.6 | 0.11.0 | see finding 2 | remove now; re-adopt at 0.11 only if T6 decides so |
| image / image_hasher | 0.25 / 2.0 | 0.25.10 / 4.0.2 | future perceptual hashing | remove; re-add with the feature |
| fastcdc | 3.1 | 5.0.0 | future content-defined chunking | remove; re-add with the feature |
| backoff | 0.4 | 0.4.0 (2021, unmaintained) | retries | remove; use `backon` if retries are needed |
| indicatif | 0.17 | 0.18.6 | progress bars | remove, or wire it into scan |
| futures, bytes, url, thiserror | | | leftovers from the smugmug-crate version | remove |
| rstest_reuse, mockall, test-case, wiremock | | | test plans never realized | remove |

## Proposed order

- **T2.1** `nix flake update` + fenix stable (Rust 1.101). Fix new lints. Tests green.
- **T2.2** (optional) drop flake-utils.
- **T2.3** edition 2024 via `cargo fix --edition`, its own commit; revert if not green.
- **T3.0** remove the unused dependencies (one commit). This shrinks every later step.
- **T3.1** `cargo update` within semver (one commit). Together with T3.0 this clears all 36 `cargo audit` vulnerabilities; re-run `cargo audit` to confirm.
- **T3.1b** replace the unmaintained `chrono` with `jiff` (2 files, one commit).
- **T3.2-T3.7** one major per commit, in the order above: reqwest, config, infer, walkdir, redb, then the dev-deps (criterion, rstest, serial_test).
- **Deferred to T6:** re-adopting the `smugmug` crate (0.11); redb vs SQLite as the index (see the ecosystem survey); `cargo clean` between T3 steps because of disk.

## Tool output

All three ran on 2026-12-29. `cargo outdated` came from the dev shell. `cargo audit` 0.21.2 in the dev shell cannot parse the current advisory DB (`unsupported CVSS version: 4.0` on RUSTSEC-2026-0033), so audit and machete ran from current nixpkgs (`nix shell nixpkgs#cargo-audit nixpkgs#cargo-machete`: cargo-audit 0.22.2, cargo-machete 0.9.2). The T2 flake update fixes the dev shell's cargo-audit; cargo-machete should be added to the dev shell.

### cargo outdated -R (locked -> compatible / latest)

| Crate | Locked | Compatible | Latest | Kind |
|---|---|---|---|---|
| anyhow | 1.0.99 | 1.0.105 | 1.0.105 | normal |
| assert_cmd | 2.0.17 | 2.2.2 | 2.2.2 | dev |
| async-trait | 0.1.89 | 0.1.95 | 0.1.95 | normal |
| blake3 | 1.8.2 | 1.8.9 | 1.8.9 | normal |
| bytes | 1.10.1 | 1.12.2 | 1.12.2 | normal |
| chrono | 0.4.41 | 0.4.46 | 0.4.46 | normal |
| clap | 4.5.47 | 4.6.10 | 4.6.10 | normal |
| config | 0.14.1 | - | 0.15.27 | normal |
| criterion | 0.5.1 | - | 0.8.2 | dev |
| fastcdc | 3.2.1 | - | 5.0.0 | normal |
| futures | 0.3.31 | 0.3.34 | 0.3.34 | normal |
| image | 0.25.8 | 0.25.10 | 0.25.10 | normal |
| image_hasher | 2.0.0 | - | 4.0.2 | normal |
| indicatif | 0.17.11 | - | 0.18.6 | normal |
| infer | 0.16.0 | - | 0.22.0 | normal |
| mockall | 0.13.1 | - | 0.15.0 | dev |
| object_store | 0.11.2 | - | 0.14.3 | normal |
| once_cell | 1.21.3 | 1.21.4 | 1.21.4 | dev |
| predicates | 3.1.3 | 3.1.4 | 3.1.4 | dev |
| proptest | 1.7.0 | 1.12.0 | 1.12.0 | dev |
| rayon | 1.11.0 | 1.12.0 | 1.12.0 | normal |
| redb | 2.6.3 | 2.6.4 | 5.0.1 | normal |
| reqwest | 0.12.23 | 0.12.28 | 0.13.6 | normal |
| rstest | 0.23.0 | - | 0.29.1 | dev |
| rstest_reuse | 0.7.0 | 0.7.2 | 0.7.2 | dev |
| serde | 1.0.219 | 1.0.230 | 1.0.230 | normal |
| serde_json | 1.0.143 | 1.0.157 | 1.0.157 | normal |
| serial_test | 3.2.0 | 3.5.0 | 4.0.1 | dev |
| smugmug | 0.6.0 | - | 0.11.0 | normal |
| tempfile | 3.21.0 | 3.27.0 | 3.27.0 | dev |
| test-case | 3.3.1 | 3.4.1 | 3.4.1 | dev |
| thiserror | 2.0.16 | 2.0.27 | 2.0.27 | normal |
| tokio | 1.47.1 | 1.55.1 | 1.55.1 | normal |
| tracing | 0.1.41 | 0.1.45 | 0.1.45 | normal |
| tracing-subscriber | 0.3.20 | 0.3.24 | 0.3.24 | normal |
| url | 2.5.7 | 2.5.9 | 2.5.9 | normal |
| walkdir | 2.5.0 | 2.5.1 | 3.1.1 | normal |

It also warns that reqwest's `rustls-tls` feature is obsolete in 0.13.6 (matches the T3.2 note). Crates not listed (dotenvy, pretty_assertions, wiremock) are current.

### cargo audit: 36 vulnerabilities, 16 warnings

Every vulnerability is in the lockfile's transitive tree and is fixed either by T3.1 (`cargo update` within semver) or by T3.0 (removing unused deps). None needs a major bump.

| Crate (locked) | Advisories | Fixed in | Pulled in by | Fix step |
|---|---|---|---|---|
| openssl 0.10.73 | 9 (RUSTSEC-2026-0463, -0473..-0479): buffer overflows / OOB in key wrap, derive, digest, PEM callback | >= 0.10.80 | native-tls <- reqwest 0.12 (also via object_store) | T3.1; gone entirely if reqwest 0.13 drops native-tls |
| quinn-proto 0.11.13 | 8 (RUSTSEC-2026-0037, -0185, -0338..-0340, -0342, -0523, -0524): QUIC DoS/panics | >= 0.11.19 | reqwest (rustls/http3 path) | T3.1 |
| quinn-udp 0.5.14 | 1 (RUSTSEC-2026-0538) | >= 0.5.16 | reqwest | T3.1 |
| rustls 0.23.31 | 4 (RUSTSEC-2026-0285, -0346, -0348, -0349): incl. TLS secrets in Debug, key-exchange downgrade | >= 0.23.46 | reqwest | T3.1 |
| rustls-webpki 0.103.4 | 5 (RUSTSEC-2026-0049, -0098, -0099, -0104, -0382): name constraints, CRL, distrusted intermediates | >= 0.103.16 | rustls | T3.1 |
| webpki-roots 1.0.2 | 1 (RUSTSEC-2026-0381): distrusted emSign intermediates | >= 1.0.10 | reqwest | T3.1 |
| serde_json 1.0.143 | 3 (RUSTSEC-2026-0649, -0650, -0659): incl. stack overflow on untrusted input | >= 1.0.157 | direct | T3.1 |
| quick-xml 0.37.5 | 2 (RUSTSEC-2026-0194, -0195): DoS | >= 0.41.0 | object_store 0.11 only | T3.0 (remove object_store) |
| bytes 1.10.1 | 1 (RUSTSEC-2026-0007): overflow in `BytesMut::reserve` | >= 1.11.1 | direct (unused) + tokio/hyper | T3.1 |
| crossbeam-epoch 0.9.18 | 1 (RUSTSEC-2026-0204) | >= 0.9.20 | rayon | T3.1 |
| h2 0.4.12 | 1 (RUSTSEC-2026-0258): unbounded empty DATA frames | >= 0.4.16 | hyper <- reqwest | T3.1 |
| url 2.5.7 | 1 (RUSTSEC-2026-0592) | >= 2.5.9 | direct (unused) + reqwest | T3.1 |

Warnings (informational):
- **unmaintained:** backoff 0.4.0 (RUSTSEC-2025-0012, direct but unused: remove), **chrono 0.4.41 (RUSTSEC-2026-0543, direct, 2 files)**, humantime 2.2.0, instant 0.1.13, number_prefix 0.4.0 (via indicatif 0.17: remove indicatif or bump to 0.18), paste 1.0.15, pin-utils 0.1.0, rustls-pemfile 2.2.0.
- **unsound:** anyhow 1.0.99 (`downcast_mut`, fixed by T3.1), rand 0.7/0.8/0.9 (custom logger), rustix 1.0.8, scc 2.4.0 (via serial_test), tokio 1.47.1 (`AsyncFd::new`, fixed by T3.1).
- **yanked:** pin-project-lite 0.2.16 (T3.1).

Reconciliation: the chrono question from the matrix is answered. chrono is now flagged unmaintained (RUSTSEC-2026-0543). It is used in 2 files, so T3 or T6 should replace it with `jiff`, as smugmug_rs did. This is low-risk and can be its own T3 commit after T3.1.

### cargo machete: 10 unused

`backoff, bytes, fastcdc, futures, image, image_hasher, indicatif, object_store, thiserror, url`. This confirms 10 of the 14 in finding 1. Machete matches names in source text, so it misses the other 4. `smugmug` hides behind the module path `smugmug::SmugMugStrategy` (`src/storage/mod.rs:83`), which is our own module, not the crate. `test-case` hides behind the variable `test_cases` (`src/logging.rs:76`). `rstest_reuse`, `mockall` and `wiremock` have no match in `src/`, `tests/` or `benches/` (`rg`), so they are unused as well. Finding 1 stands: remove all 14 in T3.0.
