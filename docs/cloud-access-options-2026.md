# Cloud access and authorization: the big picture (2026-12-29)

Re-evaluation of decision D4 in [direction-decision-2026.md](direction-decision-2026.md). The earlier recommendation ("`smugmug` crate 0.11 for SmugMug + `rclone lsjson` for the others + Takeout") was rejected as too narrow. This document steps back and asks: **how should wupdedup authorize against, and talk to, ANY external cloud, in one abstract, modern way?** Facts were checked on 2026-12-29 against rclone master (sparse clone in `~/src/rclone`), the rclone and OpenDAL issue trackers, crates.io and vendor docs. Links are given inline.

Glossary: **rclone** = the Go command-line tool that speaks to about 60 cloud storage services. **Remote** = one configured cloud account in rclone (for example `gdrive:`). **Backend** = rclone's code for one service type. **OAuth** = the "log in on the provider's page, the app gets a token" scheme; **OAuth 2** (Google, Microsoft, Dropbox) uses expiring access tokens plus a refresh token; **OAuth 1.0a** (SmugMug, Flickr) signs every request with a long-lived token and secret. **Provider hash** = a fingerprint of file content that the cloud stores and returns in a listing, so nothing has to be downloaded. **Trait** = a Rust interface. **FFI** = calling a C library from Rust.

## 1. The problem in plain language

wupdedup must answer one question for every file it can see, wherever it lives: "what is its content fingerprint, how big is it, where is it". Today it can only do that for local disks. For clouds it needs two things per provider: **permission** (log in, keep the login fresh, store the secret safely) and **a way to list files with their fingerprints** (and, later, to delete or move a duplicate).

Doing this per provider inside wupdedup does not scale:

```
per-cloud work if wupdedup owns everything
├─ Google Drive   register a Google app, OAuth 2 + PKCE, refresh, app verification for the drive scope
├─ OneDrive       register an Entra app, OAuth 2, refresh, Graph paging, quickXorHash
├─ Dropbox        register a Dropbox app, OAuth 2, refresh, content_hash
├─ SmugMug        API key, OAuth 1.0a signing, PIN flow, tokens that never expire
├─ B2, S3, Box, pCloud, WebDAV, SFTP, ...  one more each
└─ secret storage keyring on desktop, nothing on headless/WSL, a file fallback
```

What the owner wants instead, and what this document tests, is one layer that already solved all of that:

```
wupdedup
├─ INDEX + PLAN        ──► SQLite (D1), plan-then-apply (D3)
├─ SOURCE TRAIT        ──► list(entries with size, mtime, hashes) / open / optional mutate
│   ├─ LocalSource     ──► walk the disk, compute BLAKE3 + MD5 + SHA-1 + quickXor + Dropbox hash
│   ├─ RcloneSource    ──► one adapter for every rclone remote   <── auth lives HERE, in rclone
│   └─ ArchiveSource   ──► Takeout / Flickr / exporter zips, read in place
└─ (no cloud credentials, no OAuth code, no token storage in wupdedup)
```

**History check (honest correction).** The owner remembers rclone being added as a dependency so it could do exactly this. The git history does not show that: `git log --all -S rclone` over every branch finds rclone only in prose. The Jan 2023 Go README (`67be1e2`) **rejected** rclone ("no recursive listing on many providers", "no metadata-only hash fetch", "tied to rclone's config", "bloated") while noting librclone as the newer route; the 2026 survey ([ecosystem-survey-2026.md](ecosystem-survey-2026.md)) reversed that and recommended it; neither `Cargo.toml`, `flake.nix`, nor nixcfg has ever pulled in rclone. The only cloud library ever declared was `object_store` (never used, removed in `9b57ee7`). The intent is right; this document turns it into a design.

## 2. Recommendation

**Make rclone the single cloud and auth layer: one `RcloneSource` adapter behind a new source trait, rclone owns every login, and wupdedup stores no cloud secrets at all.** For SmugMug, use the open rclone SmugMug backend PR [rclone#9963](https://github.com/rclone/rclone/pull/9963) (run a Nix-patched rclone until it merges, and help it merge); keep a Rust adapter on the `smugmug` 0.11 crate only as a fallback behind the same trait. Takeout and exporter archives are offline sources of the same trait.

## 3. Options compared

| Option | Who owns auth | Clouds covered | Hashes without download | SmugMug | Build / runtime cost | Maturity | Verdict |
|---|---|---|---|---|---|---|---|
| **A. rclone subprocess (`lsjson`, `cat`, `deletefile`) behind one adapter** | rclone (config file, refresh, encryption, `rclone authorize`) | ~60 backends, all Tier 1 drives | Yes, every backend with native hashes | via PR #9963 (patched build until merged) | runtime binary only; zero Rust deps | rclone v1.76.1, very active | **RECOMMENDED** |
| A2. rclone `rcd` HTTP API (same adapter, other transport) | rclone | same | Yes (`operations/list` with `opt.showHash`) | same | long-lived daemon, socket auth | API marked stable-ish, no versioning promise; Rust client `rclone-sdk` 1.76 | keep as a later transport for `apply` |
| B. librclone via FFI (`librclone` crate) | rclone, in-process | same | Yes | same | Go toolchain + cgo at build time, `.so` in the Nix closure | crate 0.9.0 is from 2025-02 (rclone 1.69); upstream says "experimental" | reject |
| C. rclone `serve s3`/`webdav` or `mount` + a generic Rust client | rclone | same | serve: partial (WebDAV `oc:checksums`, S3 ETag); mount: no | same | two layers, a local server to secure | works (Kopia does it) | reject for scanning |
| D. Apache OpenDAL | **wupdedup** (OpenDAL takes tokens, does not run OAuth or persist refreshes) | ~100 services, no iCloud/Box/Proton/Mega/SmugMug | **No** for gdrive/onedrive/dropbox | none | large Rust dependency tree, breaking minors | 0.60.0, no 1.0 | reject now, watch |
| E. In-app clients (`oauth2` 5.x + `keyring` 4.x + per-cloud SDK crates) | **wupdedup** | what you write | what you write | `smugmug` crate | per-provider app registration, verification, secret storage | each piece mature, the sum is a product | reject |
| F. Unified SaaS API (Apideck, Merge) | a third-party vault | Drive/OneDrive/Dropbox/Box/SharePoint | partly | none | paid, your tokens and file list leave your machine | commercial | reject |
| G. Rust adapter per cloud only where rclone has nothing (the earlier "smugmug crate" plan) | split: rclone + wupdedup for SmugMug | same as A | same | `smugmug` 0.11, OAuth 1.0a in wupdedup | one in-app auth path to keep | crate: 1 star, 1 maintainer | **fallback** for SmugMug only |

## 4. Why each rejected option was rejected

- **A2 (rcd HTTP API) is not rejected, only deferred.** It is the same rclone, same auth, same hashes; it pays off when `apply` issues many small calls (one delete per duplicate) or when one long-lived process should own token refresh. For a scan, `rclone lsjson` streams one JSON object per line ([docs](https://rclone.org/commands/rclone_lsjson/)), while `operations/list` returns one big JSON reply, so the subprocess is the better first transport. The adapter hides which transport is used.
- **B (librclone FFI).** Upstream says the interface is "experimental and may change" ([librclone README](https://github.com/rclone/rclone/blob/master/librclone/README.md)); it needs Go and a C compiler at build time; the Rust binding is 22 months old (rclone 1.69). It gives nothing the subprocess does not (librclone is only a thin `RcloneRPC` wrapper over the same rc calls), but it welds a Go runtime into the Rust binary and the Nix build.
- **C (serve / mount).** `rclone mount` exposes bytes only: hashing a mounted cloud means downloading every file, the exact cost provider hashes avoid. `serve webdav` does publish owncloud `checksums` and `serve s3` publishes ETags, so a WebDAV or S3 client could get some hashes, but that is a second protocol translation (rclone native -> WebDAV/S3 -> Rust client) to reach the same data `lsjson` already gives, plus a local server to protect. Kopia uses this pattern (it starts `rclone serve webdav` with a temporary TLS key and htpasswd; see [rclone_storage.go](https://github.com/kopia/kopia/blob/master/repo/blob/rclone/rclone_storage.go)) because its storage layer only speaks WebDAV-like blobs; wupdedup does not have that constraint.
- **D (OpenDAL).** Three blockers. (1) Auth is still ours: the Gdrive service wants a refresh token plus client id/secret and the docs do not describe a login flow or writing refreshed tokens back ([docs.rs](https://docs.rs/opendal/latest/opendal/services/struct.Gdrive.html)); Spacedrive v2, which built its cloud volumes on OpenDAL, still documents "manual credential setup" with PKCE "planned" ([Spacedrive cloud docs](https://v2.spacedrive.com/core/cloud-integration)). (2) The drive services do not return content hashes (survey, verified in OpenDAL source 2026-12-28), which is the whole point for a dedupe tool. (3) Still 0.x with breaking minors (0.60.0, 2026-12-08). It is a good library for byte I/O inside an app; it is not an auth layer.
- **E (own OAuth + keyring + SDKs).** Every provider needs its own registered app. Google in particular: an app left in "Testing" status gets refresh tokens that expire after 7 days ([Google OAuth docs](https://developers.google.com/identity/protocols/oauth2#expiration)), and a published app asking for a Drive read scope needs Google's verification. `keyring` covers macOS Keychain, Windows Credential Manager and the Linux Secret Service, but a headless box or WSL usually has no Secret Service running, so a file fallback is needed anyway. `oauth2` 5.1 does the token exchange only: no browser, no loopback listener, no storage. rclone already ships all of this, including its own registered client IDs, `rclone authorize` for headless machines, and an encrypted config. Writing it again is a product of its own.
- **F (Unified SaaS APIs).** Apideck and Merge cover only the business drives (Drive, OneDrive, Dropbox, Box, SharePoint), cost money, and keep your OAuth tokens in their vault ([Apideck](https://www.apideck.com/blog/unified-file-storage-api-and-file-picker-ui-launch), [Merge](https://www.merge.dev/categories/file-storage-api)). For a personal photo tool that is the wrong trust model, and none covers SmugMug.
- **G (in-app SmugMug crate) as the primary SmugMug path.** It works and is small (the crate now has an RFC 5849 signer and the three-step PIN login in `src/v2/oauth.rs`, and `ArchivedMD5`/`ArchivedSize` on images), but it puts one OAuth implementation and one long-lived secret pair back inside wupdedup, which is exactly what this design removes. Kept as the fallback because the rclone PR may never merge.

## 5. Evidence

### 5.1 rclone as the universal layer

**Every way to drive it from Rust:**

| Route | How | Hashes without download | Notes |
|---|---|---|---|
| Subprocess, listing | `rclone lsjson -R --files-only --hash --no-mimetype --fast-list remote:path` | Yes; `Hashes` map per item where the backend stores hashes; `-M` adds metadata | One object per line, streamable ([lsjson](https://rclone.org/commands/rclone_lsjson/)) |
| Subprocess, hash on demand | `rclone hashsum MD5 remote:path` (`--download` to force computing) | native: yes; `--download`: no | For backends with no hash, use `--download` once, or the `hasher` overlay to persist results ([hasher](https://rclone.org/hasher/)) |
| Subprocess, read / act | `rclone cat`, `copyto`, `deletefile`, `moveto`, `delete --files-from` | n/a | `apply` can batch with `--files-from` |
| `rclone rcd` HTTP API | POST JSON: `operations/list` (`opt.recurse`, `opt.showHash`, `opt.hashTypes`), `operations/hashsum` (`download`), `operations/deletefile`, `config/create`, `config/providers`, `_async` + `job/status` ([rc docs](https://rclone.org/rc/)) | Yes | Bind to a unix socket (`--rc-addr unix:///run/user/1000/rclone.sock`); the docs warn that rc access equals shell access. Generated clients: [rclone-sdk](https://github.com/rclone-ui/rclone-sdk) (Rust + TS, 1.76.0, 2026-11-11), from the rclone-ui org that now hosts the official [Rclone UI](https://github.com/rclone/rclone-ui) |
| librclone (C library, cgo) | `RcloneRPC("operations/list", json)` in-process | Yes | Experimental; Rust crate [librclone](https://crates.io/crates/librclone) 0.9.0, 2025-02-12 |
| `rclone serve webdav/s3/restic/sftp/nfs` | local server, generic client | WebDAV: owncloud `checksums` + `--etag-hash`; S3: ETag | restic drives `rclone serve restic --stdio`; Kopia drives `rclone serve webdav` |
| `rclone mount` | FUSE filesystem | No | Only bytes; hashing = downloading |

**How rclone handles auth, and can wupdedup delegate all of it? Yes.**

- **Config file** `~/.config/rclone/rclone.conf` (override with `--config` or `RCLONE_CONFIG`). For OAuth backends rclone refreshes access tokens itself and writes them back, so "the configuration file must be writable" ([docs](https://rclone.org/docs/)).
- **First login**: `rclone config` (interactive), or `rclone config create NAME TYPE key=value` scripted; the rc/`config create` state machine (`nonInteractive`, `state`, `continue`, `result`) lets a front end such as Rclone UI drive the questions itself.
- **Headless machines** (servers, WSL without a browser): `rclone authorize "drive"` on any machine with a browser prints a token to paste back; or copy the config file; or tunnel port 53682 ([remote setup](https://rclone.org/remote_setup/)). On this WSL host, `rclone.exe authorize` on the Windows side works.
- **Encryption at rest**: `rclone config encryption set` (NaCl secretbox); the password comes from `RCLONE_CONFIG_PASS` or, better, `--password-command` / `RCLONE_PASSWORD_COMMAND` (for example `pass rclone/config`, macOS `security find-generic-password`, a PowerShell credential on Windows). Add `--ask-password=false` so a non-interactive run fails instead of hanging. rclone has no direct OS-keyring integration; the password command is the bridge.
- **Config without a file**: `RCLONE_CONFIG_<NAME>_TYPE=drive` etc., or connection strings `remote,param=value:path`, useful for tests and CI.
- **Shared OAuth client IDs**: rclone ships registered client IDs for Drive, OneDrive, Dropbox, Box and others, so the user never registers an app (rclone recommends your own Drive client ID only to avoid the shared quota).
- **Least privilege**: scan remotes can be created read-only (`scope=drive.readonly` for Drive), and a separate read-write remote used only by `apply`. The capability to mutate then comes from which remote the user configured, not from wupdedup code.

Delegation therefore means: wupdedup's config holds only `remote = "gdrive:"`; wupdedup passes through `--config` and the password-command environment, and never parses `rclone.conf`.

**Backends and hashes** (from `docs/data/backends/*.yaml` on rclone master; tier 1 = core and well tested, tier 5 = deprecated):

| Backend | Tier | Native hashes | Backend | Tier | Native hashes |
|---|---|---|---|---|---|
| Google Drive | 1 | md5, sha1, sha256 | Backblaze B2 | 1 | sha1 |
| OneDrive | 1 | quickxor | Amazon S3 + clones | 1 | md5 (single-part ETag) |
| Dropbox | 1 | dropbox | Azure Blob | 1 | md5 |
| Box | 1 | sha1 | Google Cloud Storage | 1 | md5 |
| pCloud | 1 | sha1, sha256 | WebDAV / Nextcloud | 1 | sha1 |
| Yandex | 1 | md5 | SFTP | 1 | md5, sha1 (computed remotely) |
| Koofr | 2 | md5 | Jottacloud | 2 | md5 |
| Mega | 2 | none | Proton Drive | 4 | sha1 |
| iCloud Drive | 4 | none | Google Photos | 5 | none (deprecated) |
| Archive (zip/sqfs, v1.72+) | 3 | crc32 for zip | Local | 1 | all, computed |

71 entries in total, 9 of them overlays (alias, archive, cache, chunker, combine, compress, crypt, hasher, union). MD5 is the widest common hash (Drive, S3, Azure, GCS, Koofr, Jotta, Yandex, SmugMug); SHA-1 second (Drive, Box, B2, pCloud, WebDAV, Proton). wupdedup should compute MD5, SHA-1, quickXor and the Dropbox hash for local files in the same read pass as BLAKE3, so every listed cloud file can be matched without a download.

**The 2023 objections, re-checked:** recursive listing is uniform now (`-R` uses ListR where the backend has it, otherwise rclone walks for you); metadata-only listing with hashes is `lsjson --hash`; "tied to rclone's config" is now the feature (one place for every login); "bloated" does not matter for an external binary from nixpkgs.

**SmugMug in rclone.** History: [#2267](https://github.com/rclone/rclone/issues/2267) (2018, closed for "lack of interest"), [#6495](https://github.com/rclone/rclone/issues/6495) (2022, open). Now: **[PR #9963 "smugmug: add backend"](https://github.com/rclone/rclone/pull/9963)**, opened 2026-09-23 by `smailzhu` (an earlier version, [#9747](https://github.com/rclone/rclone/pull/9747), was withdrawn for cleanup). It is 5,396 added lines (2,854 backend, 1,722 tests, docs), CI green on all platforms, GitHub says mergeable, and **zero reviews in 3 months**. It does OAuth 1.0a in `rclone config` (opens SmugMug's authorize page, asks for the 6-digit PIN, stores `access_token`/`access_token_secret`), library mode (folders and albums as a tree) and album mode, list/download/upload/delete/move, metadata, and **MD5 from `ArchivedMD5`** so `rclone md5sum` and `lsjson --hash` work without downloads. The author says live tests pass on a real account. It is AI-assisted (the description says so; rclone's CONTRIBUTING allows that if the author owns every line). The merge gate in [CONTRIBUTING](https://github.com/rclone/rclone/blob/master/CONTRIBUTING.md#writing-a-new-backend) is the real risk: maintainers require a clean `test_all` run **and a test account for the integration server**, and SmugMug is a paid service. Nobody has offered one in the PR thread.

**How hard is a SmugMug rclone backend vs a Rust client?** The rclone backend exists (above); the remaining work is review, a `test_all` run, and an account for rclone's integration server. Keeping a patched rclone meanwhile is a Nix overlay pinned to the PR commit (`overrideAttrs` on `src` and `vendorHash`), rebased when rclone releases. A list-only Rust adapter on `smugmug` 0.11 is roughly 300-500 lines plus fixtures, but it puts OAuth 1.0a and the secret pair back inside wupdedup, and its delete/move would be a second implementation of what the rclone backend already does. What the rclone route gives beyond wupdedup: `rclone copy smugmug: b2:` backups, `rclone check` against local folders, and Rclone UI, for free.

**Google Photos.** Since 2025-03-31 the Library API only returns media the calling app uploaded. rclone's backend is Tier 5, no maintainer, integration tests failing, no hashes, docs say it "can only download photos it uploaded" ([#8434 "plan to remove"](https://github.com/rclone/rclone/issues/8434), [#8567](https://github.com/rclone/rclone/issues/8567)). gphotos-sync was archived (2026-03). No live route exists for any tool: Takeout is the only complete export. Useful twist: rclone's **archive backend** (v1.72+) reads `.zip` files in place, with CRC32, even when the zip sits in a cloud (`:archive:gdrive:Takeout/takeout-001.zip`), because zip has a central directory at the end. Takeout can be delivered to Drive, Dropbox, OneDrive or Box, so "Takeout as zips, delivered to Drive, scanned through rclone" needs no local disk space. `.tgz` Takeout cannot be read this way; choose zip.

### 5.2 Rust-native abstractions

| Crate | Latest | What it gives | Auth | Hashes | Fit |
|---|---|---|---|---|---|
| [opendal](https://crates.io/crates/opendal) | 0.60.0 (2026-12-08), no 1.0 | ~100 services, uniform read/write/list | S3/GCS/Azure signing via `reqsign`; drives take tokens you obtained | `content_md5`/`etag` for object stores; drives none | watch; revisit at 1.0 with drive checksums |
| [object_store](https://crates.io/crates/object_store) | 0.14.3 | S3, GCS, Azure, HTTP, local | cloud credential chains | ETag | object stores only; was unused here |
| [rust-s3](https://crates.io/crates/rust-s3) | 0.39.2 | S3 + clones | keys | ETag | narrower than either above |
| [remotefs](https://crates.io/crates/remotefs) | 1.2.1 | SFTP/SCP/FTP/SMB/S3/WebDAV (termscp's engine) | protocol creds | none uniform | file-transfer protocols, not consumer clouds |
| [cloudset](https://crates.io/crates/cloudset) | 0.7.0 (first release 2026-11) | sans-IO WebDAV/Nextcloud/Dropbox/OneDrive/GDrive, OAuth begin helpers | partial | unverified | too young (163 downloads) |
| [oauth2](https://crates.io/crates/oauth2) | 5.1.0 | OAuth 2 code+PKCE, device flow | exchange only | n/a | building block, not a solution |
| [yup-oauth2](https://crates.io/crates/yup-oauth2) | 12.1.2 | Google-style installed/device/service-account flows with token cache file | Google-centric | n/a | Google only |
| [oauth1-request](https://crates.io/crates/oauth1-request), [reqwest-oauth1](https://crates.io/crates/reqwest-oauth1) | 0.6.1 / 0.3.0 (2024) | OAuth 1.0a signing | signing | n/a | stale; the `smugmug` crate has its own signer now |
| [keyring](https://crates.io/crates/keyring) | 4.2.0 (2026-12-27) | OS credential stores | storage | n/a | no Secret Service on headless/WSL |
| [smugmug](https://crates.io/crates/smugmug) | 0.11.0 (2026-11-27) | API v2, paging, OAuth 1.0a signer + PIN login, ArchivedMD5/Size, video | in-app | MD5 | fallback adapter |

Per-cloud SDK crates also exist (`google-drive3` 7.0, `dropbox-sdk` 0.21, `onedrive-api` 0.11, `graph-rs-sdk` 3.0.1), each with its own auth story; using them is option E.

### 5.3 Other universal approaches and how comparable tools do it

| Tool | How it reaches clouds | Lesson |
|---|---|---|
| restic | native S3/B2/Azure/GCS/SFTP; everything else through `rclone serve restic --stdio` ([backend.go](https://github.com/restic/restic/blob/master/internal/backend/rclone/backend.go)) | mature tools use rclone for the long tail |
| Kopia | native backends; rclone backend (experimental) starts `rclone serve webdav` ([docs](https://kopia.io/docs/repositories/)) | same; auth stays in rclone's config |
| git-annex | built-in `rclone gitannex` special remote | same |
| Spacedrive v2 | OpenDAL cloud volumes; credentials in the OS keyring (XChaCha20-Poly1305); OAuth PKCE still "planned" | even a well-funded Rust team did not finish in-app OAuth on top of OpenDAL |
| Rclone UI (official) | drives `rclone rcd` | rcd is a supported integration surface |
| rclone-mcp | MCP server over the rc API, generated from rclone-openapi ([PulseMCP](https://www.pulsemcp.com/servers/rclone-ui-rclone)) | agents can reach every remote through the same rc API; a security scan rated it "risky", read-only mode exists |
| czkawka | local folders only; clouds only if mounted | no cloud auth at all |
| immich-go | Takeout zips streamed in place, Immich API key | archives as a first-class source |
| PhotoPrism | local originals folder (plus WebDAV) | no cloud connectors |
| gphotos-sync | Google Photos Library API; archived 2026 | live Google Photos is dead |
| Apideck / Merge | SaaS vault holds tokens | wrong trust model for personal data |
| gocloud (Go CDK) | S3/GCS/Azure blob only | object stores, not consumer clouds |

### 5.4 SmugMug specifically

API v2 at `api.smugmug.com/api/v2`, OAuth 1.0a only (HMAC-SHA1), access tokens never expire until revoked, an API key needs an account. Images carry `ArchivedUri`, `ArchivedMD5` (MD5 of the original upload) and `ArchivedSize`. Clients: `smugmug` crate (Rust, 0.11, active, 1 star), rclone PR #9963 (Go), [tommyblue/smugmug-backup](https://github.com/tommyblue/smugmug-backup) (Go, marked unmaintained), [graveljp/smugcli](https://github.com/graveljp/smugcli) (Python, last push 2025-02).

## 6. Proposed design

**Source trait** (sketch, for the D1 schema and D3 plan/apply; not code to paste):

```rust
struct Entry { source: SourceId, path: String, id: Option<String>, size: u64,
               mtime: Option<Timestamp>, hashes: BTreeMap<HashKind, String>, // md5, sha1, quickxor, dropbox, blake3, crc32
               mime: Option<String>, provenance: Provenance }              // live, takeout(date), exporter(tool)

trait Source {
    fn caps(&self) -> Caps;                                   // which hashes, can_read, can_mutate
    fn list(&self) -> impl Stream<Item = Result<Entry>>;      // no DB writes inside a source
    async fn open(&self, path: &str) -> Result<impl AsyncRead>;
}
trait Mutator { async fn delete(&self, p: &str); async fn r#move(&self, from: &str, to: &str); }
```

Implementations:

- `LocalSource`: native walk; computes all local hashes in one read.
- `RcloneSource { remote, config: Option<PathBuf> }`: `list` = `rclone lsjson -R --files-only --hash -M`, parsed line by line; `open` = `rclone cat`; `Mutator` only if the user marks the remote read-write, implemented with `deletefile`/`moveto` (or batched `delete --files-from`). Later, the same adapter can switch to an `rcd` on a unix socket for `apply`. Startup checks `rclone version` (>= 1.72 for archives; the SmugMug-patched build when a `smugmug` remote is used) and runs with `--ask-password=false`.
- `ArchiveSource`: Takeout/Flickr/exporter zips; local zips read with a Rust zip reader, zips in a cloud through `RcloneSource` on `:archive:remote:path.zip`. Sidecar JSON attaches metadata; provenance records "takeout, date".
- Exporter folders (icloudpd, osxphotos, ente export, Amazon desktop download): plain `LocalSource` with a provenance tag.
- SmugMug: an rclone remote (patched build) by default; `SmugMugSource` on the `smugmug` crate only if PR #9963 dies.

**Auth delegation, end to end:**

```
user                     rclone                                   wupdedup
├─ rclone config         ──► OAuth page / PIN, token into rclone.conf
├─ rclone config encryption set + RCLONE_PASSWORD_COMMAND="pass rclone/config"
└─ wupdedup scan         ──► rclone lsjson ... (refreshes tokens itself)  ──► reads JSON lines, never sees a secret
```

Optional convenience later: `wupdedup source add gdrive --type drive` that shells out to `rclone config create gdrive drive scope=drive.readonly` with the TTY attached. Nix: rclone becomes a runtime input (the wrapper puts it on `PATH`), plus an overlay for the PR #9963 build; no Rust crate is added.

## 7. Before and after

| Aspect | Before | After |
|---|---|---|
| Cloud logins | SmugMug keys in `.env` / config (and leaked on `main`) | none in wupdedup; rclone config, encrypted, password from a password command |
| OAuth code in wupdedup | a fake Bearer placeholder | none |
| Clouds reachable | SmugMug (broken) | every rclone backend: Drive, OneDrive, Dropbox, Box, pCloud, B2, S3, WebDAV, Proton, iCloud Drive, SmugMug (patched) |
| Hashes | BLAKE3 local, MD5 SmugMug, no match possible | provider hashes from listings + all of them computed locally: matches with no download |
| Google Photos | not addressed | Takeout zips, read in place, also from Drive via the archive backend |
| Acting on cloud duplicates | impossible | `Mutator` via rclone, only on remotes the user marks read-write |
| Code to maintain per new cloud | a client | zero (configure a remote) |

## 8. Consequences

- **Runtime dependency on the rclone binary** (nixpkgs). JSON output of `lsjson` is a de-facto stable interface used by many scripts, but has no formal versioning; pin a minimum version and add fixture tests from recorded output.
- **SmugMug depends on an unmerged PR** until it lands: a Nix overlay to rebase per rclone release, plus a 5.4k-line AI-assisted backend we did not write. Mitigations: review and test it against the owner's account and post `test_all` results on the PR (this is the best lever for getting it merged; offering a test account to rclone's integration server is the gate, and a cost decision for the owner); keep the crate fallback ready behind the same trait.
- **One process per listing.** Fine for scans; for many single deletes in `apply`, batch them or move to `rcd`.
- **rclone writes refreshed tokens** into its config, so the config must be writable and preferably only one rclone uses a given OAuth remote at a time (or one `rcd` owns them).
- **Hashless backends** (Mega, iCloud Drive, Google Photos): wupdedup downloads once and BLAKE3s, or uses rclone's `hasher` overlay to persist hashes.
- **Users must learn `rclone config`.** That is one well-documented tool instead of a per-cloud login inside wupdedup; Rclone UI is an optional GUI for it.
- D4 in the direction doc changes; D1 needs the `hashes` map and `provenance`; D3's `Mutator` capability becomes "remote marked read-write".

## 9. Not in scope

- iCloud Photos, Amazon Photos and Ente live access (no usable API; exporter folders instead).
- A GUI for login (Rclone UI exists), an MCP interface (rclone-mcp exists over the same rc API).
- Writing new rclone backends other than helping PR #9963 land.
- OpenDAL or object_store adoption for byte I/O (revisit only if a need appears that rclone cannot serve).
- Flickr live API (Pro-only keys; use the Flickr Data export as an archive source).

## 10. Question

**How should wupdedup reach and authorize against clouds?**

1. **(Recommended) rclone owns all auth and access: one `RcloneSource` behind a new source trait; SmugMug via rclone PR #9963 (patched rclone in Nix until merged, help get it merged), `smugmug` crate only as fallback; Takeout/exports as archive sources.** wupdedup stores no cloud secrets and gains every rclone backend at once.
2. rclone for every cloud except SmugMug, which uses the `smugmug` 0.11 crate in-app (the earlier plan). No dependency on an unmerged PR, but one OAuth 1.0a implementation and secret pair stay in wupdedup.
3. Rust-native with OpenDAL plus in-app OAuth (`oauth2` + `keyring`). One language and library, but auth, app registration and token storage become ours, and drive listings lack hashes.
4. In-app clients per provider. Full control, highest cost, and the same auth burden times every provider.
