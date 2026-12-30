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

Listing remotes downloads nothing: the index for 90k SmugMug files is about 27 MB. Local and external-disk folders are hashed in place, not copied. Look-alike checks on remotes (`phash = true`) download each image once into memory and keep only the hash. Only copying photos locally needs real space: keep such copies on a Windows drive (`/mnt/c/...`, larger and outside the WSL virtual disk), not in the WSL home.

## 2. Create the remotes (each login is approved in a browser, the phone works)

| Remote | `rclone config` answers | What the login can do |
|---|---|---|
| `smugmug` | type `smugmug`; `api_key` / `api_secret` from your SmugMug key; `permissions` = `Read`; open the link, approve, paste the six-digit code | see all galleries (Full access), change nothing (Read) |
| `gdrive` | type `drive`; `scope` = `drive.readonly`; leave client id empty | read files only |
| `onedrive` | type `onedrive`; advanced: `access_scopes` = `Files.Read Files.Read.All offline_access`; drive type: personal | read files only |

Check each one: `rclone lsf smugmug: --max-depth 1`, same for `gdrive:` and `onedrive:`.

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

[[rclone]]
name = "onedrive"
remote = "onedrive:Pictures"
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

Review `plan.json`: `groups` are identical files (same size and digest), `review` lists same-moment shots and look-alike images to check by eye.

## Known limits (tracked in plan 002)

- **Copies across sources:** plans only act within one source (in each group the copy whose path sorts first is kept). The same photo on SmugMug and on Drive is listed by `wupdedup dedupe --show-only` under "Same file in several sources", never acted on, and is not in `plan.json` yet.
- **OneDrive:** rclone lists only QuickXorHash for OneDrive, not MD5, so OneDrive files are counted as "needing a download" and don't join cross-source groups yet (task P17).
- **Look-alike images on remotes:** off by default, because each image is downloaded once (`phash = true` per remote turns it on). HEIC, AVIF and RAW are not fingerprinted.
