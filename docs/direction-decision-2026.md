# wupdedup direction decisions (2026-12-29)

Six decisions (D1-D6) that set the project's direction after the 2026 modernization. Evidence: [upgrade audit](upgrade-audit-2026.md), [code review](review-2026.md), [ecosystem survey](ecosystem-survey-2026.md), plan 001 T2/T3 results.

## 1. The problem in plain language

The toolchain and dependencies are now current, but the tool itself is not safe to point at real photos yet, and its public face (`main` on GitHub) is still the old Go prototype with live-looking SmugMug secrets in it.

```
GitHub (public)                         local only (not pushed)
main  eb47728  Go prototype + .env      rust-migration  4d81be2  Rust tool (also on origin)
               (4 SmugMug secrets)        └─ modernize-2026  67bc39b  +16 commits: Rust 1.101,
                                                              edition 2024, deps current
```

| Area | State on modernize-2026 @67bc39b |
|---|---|
| Build health | Rust 1.101, edition 2024; `cargo test` 166 passed / 0 failed / 1 ignored; clippy clean; `nix flake check` green |
| Security advisories | `cargo audit` 0 vulnerabilities / 0 warnings (was 36 / 16) |
| Index store | redb 2 (an embedded key-value database); bump to redb 5 deferred because the file format changes |
| Dedupe safety | 4 CRIT (can destroy data) findings open: stale index, symlinks, same file under two paths, no confirmation |
| Cloud | SmugMug client does not work (fake auth, wrong JSON fields) and silently writes made-up entries into the index |
| Repo hygiene | `.env` with SmugMug key/secret/token on public `main`; still not in `.gitignore` here; no PR from rust-migration to main; CI workflow stale |

Glossary: **CRIT/HIGH** are the review's severity levels. **Hash** = a fingerprint of file content (BLAKE3 locally, MD5 from SmugMug). **OAuth 1.0a** = SmugMug's request-signing login scheme. **PR** = pull request. **CI** = automated checks on GitHub.

## 2. Proposed direction

Make wupdedup a trustworthy **index + reviewable plan** tool first: rotate the secrets and land the modernized Rust code on `main`, fix the data-loss bugs, then rebuild the index on SQLite with a plan-then-apply flow; cloud reach comes from the `smugmug` crate plus rclone listings, and similarity search waits.

## 3. The forks

### D1. Index store: redb 5, SQLite, or stay on redb 2

**Situation.** The index is one redb file with three hand-maintained index tables, the root of two CRIT bugs (never pruned, not scoped per bucket). Fixing them needs a schema change anyway, plus columns for cloud hashes. Both docs treat the DB as a rebuildable cache: "migration" means "delete and rescan".

**Options.** A: rewrite on redb 5 (multimap tables, `meta` table with schema version). B: replace redb with SQLite via `rusqlite`. C: stay on redb 2.6.

**Recommendation: B (SQLite).** The schema has to be rewritten either way, and SQLite turns hand-written index code into `CREATE INDEX` and `GROUP BY`, with a 20-year-stable file format anyone can inspect with `sqlite3`.

**Why not the others.** A: redb had three majors in 16 months; you keep writing your own indexes and debugging without a query tool. C: no maintenance cost today, but every index fix would be done twice (once on redb 2, again on the real store).

**Consequences.** `src/db/mod.rs` (about 600 lines) is replaced; DB tests change. Adds a bundled C library (fine under Nix). Old `wupdedup.db` files are discarded. Note: review proposal 5 assumed redb 5; the survey argues for SQLite. Evidence: [review §1.3](review-2026.md#13-redb-schema-and-indexes), [survey: SQLite](ecosystem-survey-2026.md#sqlite-via-rusqlite), [survey: redb](ecosystem-survey-2026.md#redb), [survey: key questions](ecosystem-survey-2026.md#key-questions-answered), [audit finding 3](upgrade-audit-2026.md#headline-findings).

### D2. Fix the data-loss bugs before any real dedupe run

**Situation.** `dedupe --strategy delete` acts immediately with no prompt (README promises one), trusts an index that can be stale, can keep a symlink while deleting its real target, and can delete the only copy when one folder was scanned under a relative and an absolute path. The SmugMug client fabricates duplicates on any error.

**Options.** A: one "safety" PR first (review proposals 2, 3, 4, 6, 7, plus the atomic symlink from 8), store-independent. B: fold the fixes into the D1/D3 rewrite. C: only add a README warning.

**Recommendation: A.** The key fix (re-check type, inode, size, mtime and re-hash both files right before acting) neutralizes the stale-index bug on any store, so it does not need to wait for D1.

**Why not the others.** B: the rewrite is weeks of work, and the dangerous binary would sit on `main` meanwhile. C: a warning does not stop a mistaken command.

**What A contains (review IDs):** report-only default, `--yes` for destructive strategies (R4); regular files only, canonical absolute roots (R2, R3); the pre-action gate (R1-R3, R11); temp-link-then-rename symlinks (R5); non-zero exit on failure (R12); no silent SmugMug mock fallback (§4); regression tests (T1-T3).

**Framing note.** "Symlink delete-before-link" is rated HIGH (R5), not CRIT; the CRIT symlink bug is a different one (R2: a symlink in the scanned tree becomes the kept copy and its target is deleted). Both are in scope. The cross-bucket index bug (D1, CRIT) is fixed properly by D1; the safety gate makes it harmless until then.

**Consequences.** Roughly 2-4 days. Changes the default: without `--yes`, runs only report. Evidence: [review summary](review-2026.md#summary-top-5-issues), [review §2](review-2026.md#2-correctness-risks-in-dedupe-actions), [review §7](review-2026.md#7-ranked-proposals), [survey: safety practices](ecosystem-survey-2026.md#safety-of-linkdelete-actions-practices-to-copy).

### D3. Architecture: act directly, or plan then apply

**Situation.** Today `dedupe` finds groups and acts in one pass, calling `std::fs` directly. The survey's strongest idea is "become a planner, not an actor": write a deterministic plan file that a human (or an AI agent) can review, then execute it. **Framing note:** "actor" here means "the tool performs the actions itself"; neither doc proposes the actor concurrency model. The docs also differ on who executes the plan: survey area 1 (fclones/rmlint style) has wupdedup apply its own plan; survey area 6 hands execution to rclone, git-annex or immich-go entirely.

**Options.** A: keep the one-pass executor, harden it. B: plan-then-apply inside wupdedup (`plan` writes JSON, `apply` re-verifies and executes it, with a journal for undo), plus exporters to rclone/git-annex/immich-go scripts later. C: pure planner, never executes.

**Recommendation: B.** It makes dry-run, review, resume and the undo journal (review R9) natural, and local actions such as reflink (copy-on-write clone) or hardlink stay possible.

**Why not the others.** A: no reviewable artifact, no resume, every new action repeats the safety logic. C: gives up local actions and forces users to learn git-annex or rclone just to delete a duplicate.

**Consequences.** New `plan`/`apply` commands; `dedupe` becomes a thin wrapper. The storage trait gains an optional "can mutate" capability (review proposal 18), so cloud entries never reach `fs::remove_file`. Best built on the D1 schema. A restic/Kopia snapshot before `apply` is the safety net. Evidence: [review §1.1](review-2026.md#11-strategy-trait-storagestrategy), [survey: pivot options](ecosystem-survey-2026.md#niche--pivot-options-for-wupdedup), [survey: safety practices](ecosystem-survey-2026.md#safety-of-linkdelete-actions-practices-to-copy).

### D4. Cloud access: own SmugMug client, `smugmug` crate 0.11, or rclone/OpenDAL

**Situation.** The hand-rolled SmugMug client cannot work: it sends a placeholder Bearer token where SmugMug requires signed OAuth 1.0a, and its JSON fields do not match. The crate integration was removed by accident in `15aac54`. Local files carry BLAKE3, SmugMug offers MD5, so no local-vs-cloud match can form today. Google Photos closed its library API on 2025-03-31; Google Takeout archives are the only way out.

**Framing note.** rclone and OpenDAL are not alternatives for SmugMug: **neither has a SmugMug backend**. They answer "how do we reach the other clouds". So this fork is really two questions.

**Options for SmugMug.** A: finish the raw client (write an OAuth 1.0a signer, pagination, PascalCase models). B: re-adopt `smugmug` 0.11 (has OAuth helpers, original dimensions, paging). **Options for other clouds.** C: `rclone lsjson --hash` as a subprocess behind the storage trait (reuses the user's rclone logins, returns provider hashes without downloads). D: OpenDAL library.

**Recommendation: B for SmugMug, C for everything else, plus a Takeout archive source.** And compute MD5 next to BLAKE3 for local files in the same read pass, so `(size, MD5)` matches SmugMug and Drive/S3 without downloading anything.

**Why not the others.** A: re-implements what the crate already does, with more risk. D: pre-1.0 with breaking minors, and its drive services expose no content hashes, which is the whole point. The crate's risk is its tiny maintainer base (1 star); keep it behind the trait so A remains a fallback.

**Consequences.** New dependency (smugmug 0.11), offline HTTP fixture tests, a `hashes` map per entry in the D1 schema. rclone is an optional runtime tool, not a build dependency. iCloud, Amazon and Ente come in as scanned exporter folders. Evidence: [review §4](review-2026.md#4-smugmug-integration-state), [audit finding 2](upgrade-audit-2026.md#headline-findings), [survey: SmugMug](ecosystem-survey-2026.md#smugmug), [survey: Google Photos](ecosystem-survey-2026.md#google-photos), [survey: Takeout vs APIs](ecosystem-survey-2026.md#takeoutexport-ingestion-vs-live-apis).

### D5. Perceptual or embedding similarity: now or later

**Situation.** README implies perceptual hashing; it was never built and its crates were removed in T3.0. **The survey contradicts itself:** area 4 and the synthesis say adopt pHash/dHash (a small image fingerprint) as a review-only stage; area 3 says do not build similarity at all and let Immich (self-hosted photo app) do it.

**Options.** A: add pHash now. B: later, after D1-D4, as a review-only stage (never auto-delete). C: never; hand the deduplicated tree to Immich or czkawka for similarity.

**Recommendation: B.** Exact identity across sources is the niche nobody else fills; similarity on top of an index that can delete the wrong file adds risk, not value.

**Why not the others.** A: competes with the safety and index work, and needs HEIC decoding first. C: too early; pHash is cheap once the index is sound, and Immich does not content-hash external libraries.

**Consequences.** README must stop implying the feature (review proposal 14). Embeddings (CLIP-style models) stay out. Evidence: [survey: tier summary](ecosystem-survey-2026.md#8-tier-summary-and-cost), [survey: Immich](ecosystem-survey-2026.md#immich-self-hosted), [audit finding 1](upgrade-audit-2026.md#headline-findings).

### D6. Branch fate, Go tag, and the leaked secrets

**Situation.** `main` (eb47728) is an ancestor of both Rust branches, so a PR `modernize-2026` -> `main` is a clean fast-forward of 40 commits (24 rust-migration + 16 modernization), making `rust-migration` redundant. There are no tags. The `.env` with 4 SmugMug values is on public `main` and also in the history of both Rust branches (added in eb47728, removed in 760d235). The PR will trigger the stale CI workflow (`pull_request` to `main`), which the review expects to fail.

**Options.** A: rotate-only: revoke and reissue the SmugMug key and tokens, tag `go-final` at eb47728, add `.env`/`config.local.toml` to `.gitignore`, replace the CI workflow with a thin `nix flake check` job, then open the PR. B: as A, plus purge `.env` from all history with `git filter-repo` and force-push. C: purge without rotating.

**Recommendation: A, with rotation as the very first action.** Rotation is the only step that actually kills the leak; once the values are dead, the history copy is harmless.

**Why not the others.** B: rewrites every commit SHA on every branch (plan and docs cite SHAs), needs a force-push to protected `main`, and cannot reach clones, forks or GitHub caches: cost without safety. C: leaves working secrets in existing copies; the review says rotate "whatever happens to history".

**Consequences.** Only the owner can rotate (SmugMug login). The PR puts code with known data-loss bugs on `main`; acceptable since `main` is an unrunnable Go prototype, but add a README warning until D2 merges (or merge D2 first). Evidence: [review summary item 5](review-2026.md#summary-top-5-issues), [review §6 (E1, E8)](review-2026.md#6-dx-and-ci), [review §7 proposals 1, 13](review-2026.md#7-ranked-proposals).

## 4. Before and after (if all recommendations are taken)

| Aspect | Before | After |
|---|---|---|
| `main` on GitHub | Go prototype, leaked secrets valid | Rust tool, `go-final` tag, secrets revoked |
| CI | Stale, likely red, off on this branch | Thin `nix flake check` on PRs and pushes |
| Destructive run | Immediate, no prompt, trusts stale index | Report by default; plan reviewed; apply re-verifies and re-hashes, journals each action |
| Index | redb 2, global unpruned index tables | SQLite cache with schema version, per-source rows, multiple hashes per file |
| SmugMug | Broken, fabricates data | `smugmug` 0.11 with real OAuth, MD5 matching, offline tests |
| Other clouds | None | rclone listings with provider hashes; Google Takeout archives; exporter folders |
| Similarity | Advertised, absent | Honestly marked as roadmap; pHash later, review-only |

## 5. Not in scope

- A GUI or web UI (Immich or similar is the viewer).
- Embedding/CLIP similarity, video fingerprinting, content-defined chunking.
- DuckDB analytics, an MCP/agent interface, git-annex or immich-go exporters (enabled by D1/D3, decided later).
- The faster scan pipeline (size first, partial hash, skip unchanged files; review proposal 15) and the config-layering fixes (proposal 10): worth doing, but not direction decisions.
- Switching to Spacedrive v2 (pre-beta; re-check if it ships a stable headless CLI).
- Windows support; the global pre-commit hook (nixcfg).

## 6. Questions (recommendation first)

1. **D1 index store:** (recommended) switch to SQLite, rebuilt as a cache / migrate to redb 5 / stay on redb 2 for now.
2. **D2 safety fixes:** (recommended) one safety PR before any real run / fold into the D1-D3 rewrite / README warning only.
3. **D3 architecture:** (recommended) plan-then-apply inside wupdedup, exporters later / keep and harden the one-pass executor / pure planner that never executes.
4. **D4 cloud access:** (recommended) `smugmug` 0.11 + rclone listings + Takeout source / finish the raw SmugMug client / OpenDAL.
5. **D5 similarity:** (recommended) later, review-only pHash after D1-D4 / now / never (leave it to Immich).
6. **D6 branches and secrets:** (recommended) rotate now, tag `go-final`, fix `.gitignore` and CI, PR modernize-2026 -> main, no history purge / same plus history purge / purge without rotating.
