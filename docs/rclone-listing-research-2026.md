# Fast read-only recursive listing with hashes via rclone: Drive, OneDrive personal, SmugMug

Research date 2026-12-30. Extends `docs/rclone-analysis-2026.md` (not repeated here). Source read: `~/src/rclone` master `b4c8d8d09` (paths relative to the rclone repo); SmugMug from local branch `smugmug-permissions` (PR #9963 head `4042e0d61` + our `427ee87ae` permissions commit). wupdedup code: `src/storage/rclone.rs`. External sources by URL. **V** = read at the source; **(unverified)** = secondhand, inferred or not tested.

## 0. Top findings

1. **The `/Personal Vault/**` exclude is a OneDrive-only problem, but `RCLONE_EXCLUDE` applies to every rclone process, so the Drive scan pays for it.** Any rule containing `**` or ending in `/` becomes a directory rule (`fs/filter/filter.go:342-370`), `UsesDirectoryFilters()` is then true (`fs/filter/filter.go:694-704`), and `walk.ListR` drops the backend's ListR for the per-directory walk (`fs/walk/walk.go:155-160`). Drive has no Personal Vault. Not setting the exclude for the Drive run restores ListR: measured 84 -> ~490 entries/s (~5.8x). This is the single biggest win and costs nothing.
2. **The 84 entries/s walk is most likely pacer-bound, not latency-bound.** The Drive pacer is a token bucket at `--drive-pacer-min-sleep` 100 ms = 10 requests/s with a burst of 100 (`backend/drive/drive.go:66-67`, `lib/pacer/pacers.go:161-178,192-202`). A walk makes one `files.list` per directory, so 10 req/s x ~8 entries per directory = ~84 entries/s, with rclone idle in `time.Sleep`. Idle CPU does not distinguish "waiting on the pacer" from "waiting on the network"; the test is to rerun with `--drive-pacer-min-sleep 20ms` and see whether the rate scales **(hypothesis, unverified)**.
3. **rclone's "10 transactions per second" Google quota is out of date.** Google now meters per minute in quota units: 325,000 units per user per project per minute, and `files.list` costs 100 units, so ~3,250 list calls/min (~54/s) per user (https://developers.google.com/workspace/drive/api/guides/limits, V). rclone's docs still say "The default Google quota is 10 transactions per second" (`docs/content/drive.md:2024`). With our own client id, `--drive-pacer-min-sleep 20ms` (50/s) stays under the per-user quota.
4. **Correctness risk: Drive ListR can exit 0 with a partial listing.** rclone issue #10791 (open, 2026-12-28, https://github.com/rclone/rclone/issues/10791, V): when Drive refuses a listing, ListR sometimes loses the error; `lsjson -R` exited 0 with a file missing in 9 of 250 runs. Cause in source: the error collector only records a worker error while the input channel is still open, `if e != nil && in != nil` (`backend/drive/drive.go:2324`), so an error that arrives after the feeder goroutine closed `in` is dropped. No fix PR exists. wupdedup's "exit 0 => complete => prune" rule (analysis doc 3.3) is therefore not safe for Drive with ListR until this is fixed. A small upstream patch is possible (record the error whenever `e != nil`).
5. **Second Drive ListR correctness risk: silently incomplete OR-of-parents results.** Google sometimes returns nothing or only part of the results for `('A' in parents or 'B' in parents ...)`. rclone detects only the "nothing at all" case (`fast_list_bug_fix`, `backend/drive/drive.go:691-708`, `:2173-2196`). Issue #9810 (open, https://github.com/rclone/rclone/issues/9810, V) shows a partly empty batch (352 of 639 objects) going undetected; PR #9811 (open, unmerged) proposes a fix in `backend/drive/drive.go`.
6. **Incremental scans: rclone exposes no change token.** Drive `ChangeNotify` and OneDrive delta are used only by mount/VFS polling; the only CLI surface is the undocumented `rclone test changenotify` (prints paths, no hashes). Issue #9738 asks for `rclone changes remote:` (open, https://github.com/rclone/rclone/issues/9738, V). Two usable shortcuts exist for Drive: `--max-age` is pushed into the Drive query server-side without losing ListR, and `rclone backend query` runs a flat whole-drive `files.list` (details in 1.6).
7. **OneDrive `--onedrive-delta` is not usable on a drive with a Personal Vault.** The vault is a shortcut-like remote item; delta ListR lists such folders with a plain `List` and aborts the whole listing on its error, and filters do not help because the backend lists it before filters apply (`docs/content/onedrive.md:1386-1390`, `backend/onedrive/onedrive.go:1675-1694,1745-1748`). And a directory exclude would disable ListR anyway (finding 1). OneDrive is already fast (7,960 files in under a minute); leave it on the walk.
8. **SmugMug (PR #9963) has no ListR and no review discussion at all**; listing is a `--checkers`-wide walk with serial 100-item pages per album and a 10 ms pacer. SmugMug publishes no rate-limit numbers but sends `X-RateLimit-Remaining`/`X-RateLimit-Reset` headers, which the PR does not read. Album images are cached in memory for the life of the process with no eviction.

## 1. Google Drive

### 1.1 What bounds listing speed

```
lsjson -R
├─ walk.ListR  (fs/walk/walk.go:149)
│  ├─ ListR path   ──► drive ListR: --checkers workers, up to 50 parent IDs per files.list, 1000/page
│  └─ WALK path    ──► taken if any dir filter / --files-from / --max-depth / --exclude-file
│                      one files.list per directory, --checkers in parallel
├─ PACER (one per Fs) ──► token bucket: 1 token per pacer_min_sleep (100 ms), burst 100
└─ Google quota       ──► 325,000 units/user/min, files.list = 100 units (~54 calls/s)
```

- **Pacer.** `pacer.NewGoogleDrive` builds `rate.NewLimiter(rate.Every(minSleep), burst)` (`lib/pacer/pacers.go:178`); with no recent error, each call waits `limiter.Reserve().Delay()` (`:200-202`). Defaults 100 ms / 100 (`backend/drive/drive.go:66-67`, wired at `:1407`). So the first 100 calls go out immediately and then the rate is 10 calls/s, however many `--checkers` run. After an error the sleep is `2^(n-1) s + random` up to 16 s, or the server's `Retry-After` (`lib/pacer/pacers.go:192-210`). `--checkers` only bounds concurrency; concurrent calls are not limited by the pacer unless `--max-connections` is set (`fs/pacer.go:26`, `lib/pacer/pacer.go:157-186`).
- **Walk mode** (our 84 entries/s): requests = number of directories (+ extra pages for directories with >1000 entries). Throughput = min(10 req/s, checkers / latency) x entries per directory. With 8 checkers and ~0.3-0.8 s per call the latency ceiling is ~10-25 req/s, so the 10 req/s pacer is the first limit **(estimate)**.
- **ListR mode** (our ~490 entries/s): each worker takes one queued directory and, without blocking, up to 49 more (`backend/drive/drive.go:2102-2122`, `listRGrouping = 50` at `:76`), and pages through the combined query serially (`list`, `:1024-1200`). A full group returns hundreds of entries per call, so the pacer only binds when groups are small: at the start (one root), when the queue drains near the leaves, or when `fast_list_bug_fix` has dropped grouping to 1. rclone's own docs measured 22 min -> 58 s for 10,600 dirs / 39,000 files (`docs/content/drive.md:441-459`).
- **Why ListR slows down later (candidates, unverified):** (a) `fast_list_bug_fix`: any multi-directory query that returns nothing (for example a batch of empty folders) sets grouping to 1 for **all** workers, and it is restored only after every requeued directory has been confirmed empty (`backend/drive/drive.go:2173-2213`); while it is 1, ListR runs at walk speed. Look for `Disabling ListR to work around bug in drive` / `Re-enabling ListR` in a `-vv` log. (b) Small groups late in the tree. (c) Google answers big OR-queries slowly; NiFi saw HTTP 400 "The query is too complex" with long `in parents` chains (https://www.mail-archive.com/issues@nifi.apache.org/msg185682.html, unverified). (d) 403/429 backoff; look for `pacer: low level retry` / `Rate limited` lines.
- **Not a cause for lsjson:** issue #9989 "--fast-list gets quadratic when filters exclude many files" (https://github.com/rclone/rclone/issues/9989) is in `walkRDirTree` (`fs/walk/walk.go:467`), which is used by `walk.Walk` with `--fast-list` (sync, copy), not by `walk.ListR` that `lsjson` uses. (This corrects the research agent's suggestion.)
- **Response size.** Every list request asks for `partialFields` = id, name, size, md5, sha1, sha256, trashed, explicitlyTrashed, modifiedTime, createdTime, mimeType, parents, webViewLink, shortcutDetails, exportLinks, resourceKey (`backend/drive/drive.go:75`, `getFileFields` `:1564-1582`). `--hash-type md5` does not trim it; trimming needs a patch. `-M` adds `metadataFields` (wupdedup does not pass `-M`).

### 1.2 Flag by flag

| Flag | Default | Effect on our listing | Source |
|---|---|---|---|
| `--fast-list` | off | No effect on `lsjson -R`: `walk.ListR` uses ListR without checking `UseListR` (analysis doc 1.3, `fs/walk/walk.go:149-163`). The lsjson docs say list commands use ListR by default (https://rclone.org/commands/rclone_lsjson/, V). | V |
| `--disable ListR` | - | Forces the walk. Avoids #10791 (0 failed-exit-0 runs in the issue's repro) at walk speed. | #10791 table |
| `--checkers N` | 8 | Walk: parallel directory lists. ListR: number of parallel grouped queries (`backend/drive/drive.go:2303`). Helps only if the pacer allows more calls. | V |
| `--drive-pacer-min-sleep` | 100ms | The real throughput cap. 20 ms = 50 calls/s, under the 54/s per-user quota. Forum advice is 10 ms with burst 200 and checkers 16; ncw warned in 2022 that 10 ms caused more 403s (https://forum.rclone.org/t/understanding-pacer-behavior-with-google-drive/29774, https://forum.rclone.org/t/fastest-way-to-check-for-changes-in-2-5-million-files/25957, unverified). | V (code), quota V |
| `--drive-pacer-burst` | 100 | Calls allowed back-to-back before the rate applies. Little effect on long runs. | V |
| `--tpslimit` | off | Extra global token bucket (`fs/config.go`); only lowers the rate. Do not set. | V |
| `--drive-list-chunk` | 1000 | Page size; Google caps at 1000 (https://developers.google.com/workspace/drive/api/reference/rest/v3/files/list, V). Keep 1000. | V |
| `--drive-fast-list-bug-fix` | true | Keep. Disabling it risks silently missing directories (Google bug https://issuetracker.google.com/issues/149522397). Only consider if a `-vv` log shows the grouping flapping because of many empty folders. | V |
| `--drive-skip-shortcuts` | false | **Recommended for a dedup index.** Each shortcut costs one serial `files.get` inside the list loop (`resolveShortcut`, `backend/drive/drive.go:1159-1180`, `:2430-2456`), and folder shortcuts make the same files appear a second time under another path (phantom duplicates; IDs are composite `target,shortcut`). | V |
| `--drive-skip-gdocs` | false | Google Docs have no MD5 and size -1; useless for dedup. Minor saving. | V |
| `--drive-shared-with-me` | false | Off: the root is My Drive only; shared-with-me items are not listed. Keep off. | `backend/drive/drive.go:1035-1053` |
| `--drive-trashed-only` | false | Default query adds `trashed=false` (`:1026-1031`). Keep. | V |
| `--max-age` | off | Drive is `FilterAware` (`:1423`); with ListR the filter is pushed into the query as `(modifiedTime >= T or mimeType = folder)` (`:1092-1104`, `fs/walk/walk.go:162`). Not a directory rule, so ListR is kept. See 1.6 for the mtime caveat. | V |

### 1.3 Excluding a path without losing ListR

- Directory rules are created by any pattern ending in `/` or containing `**`, and by regex filters (`fs/filter/filter.go:342-370`; https://rclone.org/filtering/). `--exclude-file` (marker-file filter) also disables ListR (`fs/walk/walk.go:158`). Check with `--dump filters`: a non-empty "directory rules" list means the walk.
- A pure file rule such as `--exclude '/Personal Vault/*'` keeps ListR: with ListR, file rules are applied after listing (`listR`, `fs/walk/walk.go:287-330`). But it excludes only direct children, and the backend still lists the folder, so it does not help where listing the folder itself fails (the OneDrive vault).
- **Best: do not use rclone filters for Drive at all.** Either set the exclude only on the process that needs it (per-source flags in wupdedup), or filter in Rust while streaming. Filtering post-listing costs nothing extra on Drive because ListR lists everything anyway.
- Alternative for a real Drive exclude: list the top level with `rclone lsjson --dirs-only remote:` and run one ListR per kept top-level folder (`remote:Folder`), plus the root's files with `--max-depth 1` (that one uses the walk but is a single call). Costs N process startups (~0.3 s each) but keeps ListR inside each.

### 1.4 Recommended Drive flag set

```
rclone lsjson -R --files-only --hash --hash-type md5 \
  --checkers 16 --drive-pacer-min-sleep 20ms \
  --drive-skip-shortcuts --drive-skip-gdocs \
  --use-json-log --log-level INFO \
  gdrive:
```

with **no** `RCLONE_EXCLUDE` / `--exclude` in the environment of this process. Expected: ListR instead of walk, ~5-6x measured (84 -> ~490 entries/s); the pacer and checkers change may add more where ListR is pacer-bound (small groups), up to ~5x on walk-mode phases **(unverified, measure)**. For >150k files: ~5 min at 490/s versus ~30 min at 84/s. If 403 `userRateLimitExceeded` lines appear, go back to 50-100 ms.

Diagnostics run (once): add `-vv --stats 30s --stats-one-line` and grep for `Disabling ListR`, `Re-enabling ListR`, `Rate limited`, `low level retry`, `search result INCOMPLETE` (`backend/drive/drive.go:1144-1146`).

### 1.5 Completeness checks for Drive

- Exit 0 is not proof of completeness (#10791). Until fixed: treat a Drive ListR scan as complete only if, in addition to exit 0, the JSON log has no `error listing`, `couldn't list directory`, `search result INCOMPLETE` or `Disabling ListR` lines, and (cheap guard) the file count did not drop by more than a threshold versus the previous scan. Or carry a fork patch for `backend/drive/drive.go:2321-2330` (record the first non-nil `e` regardless of `in`).
- `--disable ListR` is the safe-but-slow fallback for a pruning scan.

### 1.6 Incremental re-scans on Drive

- **Changes API:** rclone calls `changes.list` only from `ChangeNotify` (`backend/drive/drive.go:3250-3390`) with fields `changes(fileId,file(name,parents,mimeType))` (`:3317`): no hashes, no size. Not exposed except `rclone test changenotify remote:` (`cmd/test/changenotify/changenotify.go:27-50`), which polls from "now" and prints changed paths; it never returns a token you can store between runs. Issue #3024 (closed 2019) and #9738 (open) cover this. Using the change token across runs needs either a new backend command upstream (`rclone backend changes drive: -o token=...` emitting JSON with `newStartPageToken`; small, upstream-shaped) or calling the Drive API from Rust directly.
- **`--max-age T` on `lsjson -R`:** server-side filter, ListR kept, all folders still listed (folders always match), only recent files returned, so far fewer pages. Caveat: Drive `modifiedTime` is settable by clients; rclone and many uploaders set it to the source file's mtime, so a file uploaded today with a 2019 mtime is missed. Deletions and moves are also not seen. Good for a quick "what's new" pass, not a replacement for periodic full scans.
- **`rclone backend query gdrive: "<q>"`** (`backend/drive/drive.go:3676-3729`, `:3961-4008`): runs one flat `files.list` over the whole account with the same fields and page size, sequential pages, **buffered in memory and printed as one JSON array at the end** (not streamed). Items carry `id`, `parents`, `md5Checksum`, `size`, `modifiedTime`, `createdTime`, but no path. Uses:
  - Incremental: `"trashed = false and (createdTime > '2026-12-01T00:00:00' or modifiedTime > '2026-12-01T00:00:00')"` catches new uploads regardless of their preserved mtime (Drive search supports `createdTime`; https://developers.google.com/workspace/drive/api/guides/ref-search-terms, unverified in this session).
  - Full scan without tree recursion: `"trashed = false"` = ceil(N/1000) serial pages (~150 for 150k files) and no OR-of-parents queries, so neither #9810 nor #10791 applies. wupdedup would rebuild paths from `parents` (folders are included as `application/vnd.google-apps.folder`), keep only items reachable from the My Drive root ID (the query also returns shared-with-me and orphaned items), and handle multi-parent items. Speed depends on per-page latency, ~1-3 s for 1000 full items **(unverified)**, so ~3-8 min for 150k: similar to ListR, but simpler and more robust. Worth a measurement before building on it.

## 2. OneDrive personal

- **Listing modes.** Without `--onedrive-delta`, ListR is removed (`backend/onedrive/onedrive.go:1376-1379`) and `lsjson -R` walks with `--checkers` parallel `List`s (paged via `ListP`, `$top` = `--onedrive-list-chunk` default 1000, `:289-292`). Pacer: default pacer, 10 ms min, 2 s max (`:50-52`, `:1320`). Graph publishes no numeric limits for personal OneDrive; on 429/503 clients must honour `Retry-After` (https://learn.microsoft.com/en-us/graph/throttling-limits, https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/scan-guidance, V).
- **`--onedrive-delta`** (`:428-449`, added in v1.65 via issue #7317 and made opt-in after #7362, https://github.com/rclone/rclone/issues/7317, V): ListR via `GET /items/{id}/delta?$top=1000`, one **serial** page chain (`:1745-1751`), falls back to the drive root and discards the rest on drives that only support root delta. Keeps a `seen` map of every item ID and fills the dir cache (`:1697-1712`): memory O(items). The delta token is thrown away; nothing incremental is exposed. Items that are shared/remote folders are listed with a recursive plain `List` (`:1675-1694`, `:1739-1742`), and an error there aborts the whole ListR. That is exactly the Personal Vault case: "A recursive listing with --fast-list stops at the first error ... Filters don't help here as the folder is listed by the backend before the filters are applied - use --disable ListR" (`docs/content/onedrive.md:1386-1390`, Nick Craig-Wood, 2026-09-23). Verdict: do not enable delta on this drive unless an upstream patch makes delta skip (log and count) failing shared folders or the vault. Delta API facts for any future direct use: duplicates possible (use the last), deleted items have a `deleted` facet, old tokens return HTTP 410 (resync), track by id because `parentReference` has no path in delta (https://learn.microsoft.com/en-us/graph/api/driveitem-delta, V).
- **Hashes.** Only QuickXorHash. rclone: "From July 2023 QuickXorHash will be the only available hash for both OneDrive for Business and OneDrive Personal" (`backend/onedrive/onedrive.go:359-379`; `--onedrive-hash-type` can request sha1/sha256/crc32 but they come back empty). Microsoft: "quickXorHash is the only value that is guaranteed to be available for both OneDrive for work or school and OneDrive for home"; for sha256Hash "This property isn't supported" (https://learn.microsoft.com/en-us/graph/api/resources/hashes, V). An official Microsoft SHA1-retirement announcement was not found (unverified). Consequence stands: match OneDrive by computing QuickXor locally (P17).
- **Personal Vault best practice.** Locked vault: HTTP 400 `invalidResourceId: ObjectHandle is Invalid`, contents unreachable via API (rclone docs above; third-party reports, unverified). With the walk, the error is per-directory and the rest is listed, but the exit code is non-zero, so wupdedup marks the scan incomplete. Excluding `/Personal Vault/**` (directory rule) is right for OneDrive because OneDrive has no usable ListR anyway: no cost there. Apply it only to the OneDrive process, not via a global `RCLONE_EXCLUDE`. If the vault ever should be indexed: unlock it in the OneDrive app (unlocks for ~20 min, unverified) and list `onedrive:Personal Vault` separately.
- **Speed.** 7,960 files in under a minute is fine. If it grows: `--checkers 16` is the only lever; the 10 ms pacer is not binding.

## 3. SmugMug (PR #9963)

- **Listing.** `List` only, no `ListR`/`ListP` (`backend/smugmug/smugmug.go:618`, branch `smugmug-permissions`). A folder lists child nodes via `!children?count=100&_verbosity=1` (`:1310-1328`); an album lists all images via `!images?count=100&_verbosity=1`, following `Pages.NextPage` **serially** (`:1236-1255`). Parallelism comes only from the walk's `--checkers` across folders/albums. `listLibrary` resolves the path from the root per directory (`:881-907`), cheap after the first time because child nodes are cached.
- **Pacing.** `pacer.NewDefault` with 10 ms min / 2 s max (`:55-56`, `:543`), so ~100 request starts/s; retries 429 and 5xx and honours `Retry-After` (`:70`, `shouldRetry` `:2517-2523`). SmugMug: "Authenticated requests are limited per-user-per-application", fixed windows reported in `X-RateLimit-Remaining` / `X-RateLimit-Reset`, 429 + `Retry-After` when exceeded, no published numbers (https://api.smugmug.com/api/v2/doc/advanced/rate-limits.html, V). The PR does not read `X-RateLimit-*` (no match in the file).
- **Page size.** `count` "may be clamped to a per endpoint defined maximum value", no maximum published (https://api.smugmug.com/api/v2/doc/tutorial/paging.html, V); third-party reports suggest 100 is the cap (unverified). So `listChunkSize = 100` may already be the maximum; a `list_chunk` option is only worth adding after testing `count=1000` against the live API.
- **Memory.** Every album's image list is cloned into `f.imagesCache` for the life of the process with no eviction (`cacheAlbumImages`, `:1195-1208`): memory O(all images) during a full `lsjson -R`. Probably ~100-300 MB for 100k images (unverified); fine for now, worth noting upstream.
- **Review status.** Zero comments, reviews or inline comments; no discussion of performance or rate limits; no activity since 2026-09-23 (checked with `gh` read-only; V).
- **Levers.** `--checkers 16` (or 32) is the only one; watch the log for `429` / `Retry-After`. Directory excludes cost nothing here (no ListR to lose).

## 4. Incremental re-scans (summary)

| Backend | Change feed in API | Exposed by rclone CLI? | Practical option today |
|---|---|---|---|
| Drive | `changes.list` + `startPageToken` | No (only `rclone test changenotify`, paths only, token not persisted; #9738 open) | `--max-age` (ListR kept, server-side, misses preserved-mtime uploads, deletes, moves) or `backend query` with `createdTime`/`modifiedTime`; full scans for deletions |
| OneDrive | delta + token (deleted facet) | No (delta used internally for ListR and ChangeNotify; token discarded) | Full walk (cheap at our size) |
| SmugMug | none documented here (not researched further) | No | Full walk; maybe per-album `LastUpdated` to skip unchanged albums (unverified, would need backend work) |

Upstream-shaped option: a backend command `changes` for Drive and OneDrive (`-o token=...`, JSON out incl. hashes and new token). Matches #9738's request; medium effort; outward-facing (needs owner approval).

## 5. lsjson -R memory and streaming

- `lsjson` streams: ListR results are delivered in batches of 100 (`fs/list/helpers.go:37-42`) and printed per item; the walk prints per directory. No sorting or `--list-cutoff` involvement (that is for sync, `docs/content/docs.md:1973-1984`).
- What does grow: Drive dir cache (one entry per folder) and the ListR overflow queue of pending folders (`backend/drive/drive.go:2262-2283`); OneDrive delta `seen` map (all IDs); SmugMug album cache (all images). All O(items) but small per item; rclone's rule of thumb is 1-2 KB per object (forum, unverified). No issue specific to `lsjson` memory on huge remotes was found.
- `rclone backend query` and the rc `operations/list` both buffer the whole result.

## 6. Recommended changes for wupdedup (ranked by expected impact)

| # | Change | Expected impact | Effort | Risk |
|---|---|---|---|---|
| 1 | **Per-source rclone flags instead of global `RCLONE_*` env**: add `exclude` (list) and `extra_args` to `[[rclone]]` (`src/config/mod.rs:86`), pass them only to that source's `lsjson`. Drive gets no exclude; OneDrive gets `/Personal Vault/**`. Update `docs/DRY-RUN.md:39` to stop recommending a global `RCLONE_EXCLUDE`. | Drive ListR restored: measured ~5.8x (84 -> ~490 entries/s), ~30 min -> ~5 min for 150k files | Small | Low |
| 2 | **Drive completeness guard** for #10791/#9810: treat exit 0 as complete only if the JSON log has no listing errors, `search result INCOMPLETE` or `Disabling ListR`, and the file count did not fall sharply versus the last scan; otherwise skip pruning. Optionally carry a fork patch for `backend/drive/drive.go:2324` and propose it upstream on #10791 (owner approval). | Prevents wrongly pruning index rows after a silently partial Drive scan | Small (guard), small (patch) | Low |
| 3 | **Drive pacer/checkers defaults** in `extra_args`: `--drive-pacer-min-sleep 20ms --checkers 16`. Measure once with and without. | Up to ~2-5x where the pacer binds (walk phases, small ListR groups); possibly little in steady ListR (unverified) | Trivial | Low-medium (403 backoff if too aggressive; fall back to 50-100 ms) |
| 4 | **`--drive-skip-shortcuts`** (and `--drive-skip-gdocs`) for Drive sources. | Removes one serial API call per shortcut and phantom duplicate paths in the dedup index | Trivial | Low (shortcut targets in other folders are still indexed at their real path) |
| 5 | **One diagnostic `-vv` Drive run** to explain the ListR slowdown (grouping flips, 403s, INCOMPLETE). | Decides whether `fast_list_bug_fix` or the pacer is the late-run limit | Trivial | None |
| 6 | **Evaluate `rclone backend query` as a Drive full-scan and incremental path** (flat pages, rebuild paths from parent IDs in Rust, reachability from the root ID). | Simpler, robust (no OR-of-parents bug, no ListR race); speed similar or better (unverified); cheap incremental via `createdTime`/`modifiedTime` | Medium (new parser + path reconstruction; output is buffered, not streamed) | Medium (shared/orphan/multi-parent semantics) |
| 7 | **SmugMug: `--checkers 16`** and count 429s in the first real run; later, upstream suggestions on PR #9963 (read `X-RateLimit-*`, bounded image cache, test larger `count`). | Up to ~2x on SmugMug full scans if not rate limited (unverified) | Trivial (flag); medium (PR suggestions, owner approval) | Low |
| 8 | **Incremental `--max-age` pass for Drive** between full scans. | Minutes-scale "what's new" scans, ListR kept | Small | Medium: misses uploads with preserved old mtimes, deletes and moves; never prune from it |
| 9 | **OneDrive: keep the walk; do not enable `--onedrive-delta`** while a Personal Vault exists. Possible upstream patch: delta ListR logs and skips failing shared folders (the vault) instead of aborting. | None now (OneDrive already <1 min) | - / medium (patch) | - |
| 10 | **Upstream `rclone backend changes`** (Drive changes token, OneDrive delta token) per #9738. | True incremental scans incl. deletions | Medium-large | Outward-facing; owner approval |

## 7. Open / unverified

- Whether the 84 entries/s walk is pacer-bound (test: `--drive-pacer-min-sleep 20ms`).
- Cause of the late ListR slowdown (needs the `-vv` run).
- Real per-page latency of `backend query` on the owner's Drive.
- SmugMug `count` maximum, rate-limit numbers, cache memory at full size.
- Whether OneDrive delta returns the Personal Vault as a remote-item folder (inferred from rclone's docs, not tested).
- Drive search support for `createdTime` in `q` (expected per Google's search-terms page; not fetched in this session).
