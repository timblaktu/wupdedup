# Dry run: index several sources and review a plan, changing nothing

A dry run is `scan` (index every configured source) then `plan` (write the duplicate and look-alike groups to a file) then `apply` without `--yes` (run the safety check, report). Nothing is moved, deleted or uploaded: every remote below is read-only (`read_write = false` is the default), and SmugMug is authorized with Read permission, so even its token cannot change the library.

Run everything from one working directory, e.g. `~/wupdedup-run/`. The index (`wupdedup.db`), the plan and `config.local.toml` live there. `config.local.toml` is git-ignored; keep it out of any repository anyway.

## 1. Protect the rclone config

rclone keeps the cloud logins. Encrypt its config with a password kept in a password manager, here a Bitwarden item read with `rbw`:

```bash
rbw generate --no-symbols 40 'rclone config' wupdedup >/dev/null
export RCLONE_PASSWORD_COMMAND='rbw get "rclone config"'   # rclone splits on spaces and honors only double quotes
rclone config encryption set --password-command "$RCLONE_PASSWORD_COMMAND"
```

Keep `RCLONE_PASSWORD_COMMAND` exported in every shell that runs wupdedup or rclone (rbw must be unlocked); wupdedup's rclone child inherits it.

When creating a remote non-interactively with an API secret (`rclone config create ... api_secret=... --non-interactive`), add `--obscure`: a hex secret otherwise passes rclone's "already obscured" guess, is stored raw, and the SmugMug backend then fails with "api_secret must be stored obscured".

## Disk space

Listing remotes downloads nothing: the index for 90k SmugMug files is about 27 MB. Local and external-disk folders are hashed in place, not copied. Look-alike checks on remotes (`phash = true`) download each image once into memory and keep only the hash. Only copying photos locally needs real space: keep such copies on the data disk `/mnt/data/photos/...` (a separate WSL virtual disk on the C: SSD, planned 2026-12-30, not mounted yet), not in the WSL home and not under `/mnt/c` (measured 57-83 MB/s, small-file operations about 15x slower).

## 2. Create the remotes (each login is approved in a browser, the phone works)

| Remote | `rclone config` answers | What the login can do |
|---|---|---|
| `smugmug` | type `smugmug`; `api_key` / `api_secret` from your SmugMug key; `permissions` = `Read`; open the link, approve, paste the six-digit code | see all galleries (Full access), change nothing (Read) |
| `gdrive` | type `drive`; `scope` = `drive.readonly`; `client_id` / `client_secret` from your own Google Cloud OAuth client (Desktop app, Drive API enabled, you as test user): rclone's shared client id gets `Error 403: rate_limit_exceeded` | read files only |
| `onedrive` | type `onedrive`; advanced: `access_scopes` = `Files.Read Files.Read.All offline_access`; drive type: personal | read files only |

Check each one: `rclone lsf smugmug: --max-depth 1`, same for `gdrive:` and `onedrive:`.

**Approving a localhost login on the phone** (Drive, OneDrive): rclone waits on `http://127.0.0.1:53682/`, which only the laptop can reach. Get the provider's real login link with `curl -s -o /dev/null -w '%{redirect_url}\n' 'http://127.0.0.1:53682/auth?state=...'`, approve it on the phone, then copy the address of the "can't reach localhost" page it lands on (`http://localhost:53682/?code=...&state=...`) and request it on the laptop with `curl -s '<that address>'` within a few minutes. rclone answers "Success!" and stores the token.

**Drive login: one process, check the scope.** rclone's drive backend sets its OAuth scope only in the first config step, so a stepwise non-interactive login (`rclone config update gdrive --continue ...`, a new process per step) asks Google for FULL `drive` access even with `scope = drive.readonly`. Log in with `rclone config reconnect gdrive:` instead (one process) and, before approving, check that the login link says `scope=...auth%2Fdrive.readonly`. Confirm afterwards with Google's tokeninfo endpoint (`https://oauth2.googleapis.com/tokeninfo?access_token=...`).

**OneDrive Personal Vault**: listing it fails while it is locked (`invalidResourceId: ObjectHandle is Invalid`) and the scan then stops as incomplete. Exclude it in the OneDrive source only: `exclude = ["/Personal Vault/**"]` (section 3). Never set a global `RCLONE_EXCLUDE`: it reaches every remote and turns off Drive's fast ListR listing (257,868 files took about 51 minutes instead of 7, `docs/rclone-listing-research-2026.md`); wupdedup refuses to run with it.

SmugMug's support comes from rclone PR #9963 plus a `permissions` patch. The wupdedup Nix package and dev shell put this patched rclone on PATH. Check with `rclone help backend smugmug | grep -i permissions`.

## 3. config.local.toml

```toml
db_file = "wupdedup.db"

# External disk or any folder (WSL: Windows drives are under /mnt/<letter>)
[local]
root_path = "/mnt/d/Photos/2019"     # start with one subfolder: every byte is hashed

[[rclone]]
name = "smugmug"
remote = "smugmug:"

[[rclone]]
name = "gdrive"
remote = "gdrive:"                   # or "gdrive:Photos" to narrow it
extra_args = ["--drive-skip-shortcuts"]  # shortcuts would index the same files twice; no exclude here (keeps ListR)

[[rclone]]
name = "onedrive"
remote = "onedrive:"
exclude = ["/Personal Vault/**"]     # this listing only
```

Listing a remote uses the hashes the provider stores and downloads nothing. A spinning USB disk read through WSL is the slow part: time one subfolder before adding more.

## 4. Run

```bash
wupdedup scan                    # all sources above; rerun anytime, it is incremental
wupdedup stats                   # files per source
wupdedup plan --out plan.json    # duplicate groups + review section
wupdedup apply plan.json         # safety check report only: no --yes, nothing changes
wupdedup dedupe --show-only      # also lists the same file found in several sources
```

**Incomplete or shrinking listings.** A scan removes index rows only after a complete listing. A listing that logged any ERROR line counts as incomplete even when rclone exits 0 (Drive can lose an error, rclone issue #10791): its rows are kept and the scan stops with the first errors. A complete listing of a remote that would remove more than 10% of its rows (at least 100) also keeps them and stops; if the files really are gone (after `apply --yes`, or a new `exclude`), run `wupdedup scan --accept-removals`.

Review `plan.json`: `groups` are identical files (same size and digest), `review` lists same-moment shots and look-alike images to check by eye. `apply` without `--yes` prints one "Refusing ... read-only" line per action on a read-only remote and writes no journal; redirect it to a file for large plans.

Quick summaries of a plan:

```bash
jq '{groups: (.groups|length), actions: ([.groups[].actions[]]|length)}' plan.json
jq '[.groups[] | .size * (.actions|length)] | add / 1e9' plan.json          # GB the actions would free
jq -r '[.groups[].actions[].file.path | split(":")[1] | split("/")[0]] | group_by(.) | map("\(length)\t\(.[0])") | .[]' plan.json | sort -rn | head
```

First real run (SmugMug only, 2026-12-30): `scan` listed 90,538 files in 3 minutes (index 27 MB, nothing downloaded); the plan has 15,224 groups with 16,798 delete actions worth about 71 GB, 12,490 of them under `Backups/`. `review` is empty because remotes get no EXIF or look-alike data unless `phash = true`.

OneDrive (whole personal drive, Personal Vault excluded, 2026-12-30): 7,960 files, 511 GB listed in under a minute; 428 GB of it is 1,107 mp4 videos, photos are only 1,145 jpg (0.4 GB). OneDrive provides only `quickxor` digests, so its files cannot yet match SmugMug's MD5s (plan task P17).

All three remotes in one `scan` (2026-12-30, per-source `exclude`/`extra_args`, no global `RCLONE_EXCLUDE`): 8.6 minutes in total. Google Drive came through one ListR listing in 6 minutes: 238,595 files indexed, plus 19,265 objects of unknown size (Google Docs, Sheets and Slides, which have no file to hash) skipped. No ERROR lines; 5 rows of files deleted since the last scan were removed.

## Known limits (tracked in plan 002)

- **Copies across sources:** plans only act within one source (in each group the copy whose path sorts first is kept). The same photo on SmugMug and on Drive is listed by `wupdedup dedupe --show-only` under "Same file in several sources", never acted on, and is not in `plan.json` yet.
- **Repeated SmugMug paths:** SmugMug allows two images with the same name in one album, and the index keys files by path, so such pairs collapse to one row (90,538 listed, 87,902 indexed on the first run). They are neither grouped nor acted on until rclone exposes SmugMug image IDs.
- **OneDrive:** rclone lists only QuickXorHash for OneDrive, not MD5, so OneDrive files are counted as "needing a download" and don't join cross-source groups yet (task P17).
- **Look-alike images on remotes:** off by default, because each image is downloaded once (`phash = true` per remote turns it on). HEIC, AVIF and RAW are not fingerprinted.
