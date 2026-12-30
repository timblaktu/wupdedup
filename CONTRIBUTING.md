# Contributing

## Development environment

The Nix flake pins the toolchain and tools. Run everything through the dev shell:

```bash
nix develop                    # interactive shell (cargo, clippy, rustfmt, nextest, rust-analyzer, sqlite3, ...)
nix develop -c cargo build
nix develop .#perf             # adds valgrind, perf, flamegraph, hyperfine
nix flake check                # build, clippy, doc, nextest, fmt: must pass before merging
```

Nix only sees files tracked by git: `git add` new files before running `nix build` or `nix flake check`.

Without Nix, a stable Rust toolchain supporting edition 2024 works; SQLite is bundled and TLS uses rustls, so no system libraries are needed on Linux.

## Policies

- Zero warnings. `Cargo.toml` denies warnings (`[lints.rust] warnings = "deny"`), and the flake's clippy check runs with `--all-targets -- --deny warnings`. Fix warnings rather than silencing them; an `#[allow(...)]` needs a comment saying why (for example code compiled only on some platforms).
- Format with `cargo fmt` before committing.
- Tests: see [docs/TESTING.md](docs/TESTING.md). New behaviour comes with a test; tests must be hermetic and must not assert on wall-clock time.
- Workarounds for tool or library versions get a code comment with the error text, the version, and when to remove it.
- Commit messages say what changed and why.

## Common tasks

Adding a source (storage backend):

1. Implement `Source` in a new file under `src/storage/`: `list()` streams `Entry` records and never touches the index (`scan_source` writes them); an `Err` item means the listing is incomplete. Give it a `kind()` of its own; expose a `Mutator` only if the source may be changed.
2. Add its config struct to `src/config/mod.rs` and an `Option<...>` field to `Config`.
3. Register it in `load_sources()` (`src/storage/mod.rs`) with its bucket name.
4. Add unit tests next to it and, if it is reachable from the CLI, a test in `tests/cli_test.rs`.

Adding a CLI command: add a variant to `Commands` in `src/main.rs`, a handler function, the match arm, and CLI tests.

Changing the index schema: edit `src/db/schema.sql` and bump `SCHEMA_VERSION` in `src/db/mod.rs`. The index is a rebuildable cache: old files are refused with a "delete and rescan" message, never migrated.

## Debugging

- `RUST_LOG=debug` (or `--log-level debug`) for detailed logs; the dev shell sets `RUST_LOG=debug` by default.
- Inspect an index with `sqlite3 wupdedup.db .schema` from the dev shell.
- Profile a release build with `perf record --call-graph=dwarf ./target/release/wupdedup scan --local DIR`.
