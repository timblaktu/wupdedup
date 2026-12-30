-- wupdedup index schema. The index is a rebuildable cache: any change here
-- bumps SCHEMA_VERSION in mod.rs, and old files are refused with a
-- "delete and rescan" message instead of being migrated.
--
-- Kept inside the SQL subset Turso supports (no WITHOUT ROWID, no
-- extensions) so a later move to a pure-Rust engine stays cheap.

-- One row per user-facing bucket ("local", "smugmug", ...). kind names the
-- Source implementation that scans it ('local', 'smugmug', 'rclone', 'archive', ...);
-- NULL until the first scan. Only 'local' rows are ever acted on as paths.
CREATE TABLE sources (
  id        INTEGER PRIMARY KEY,
  name      TEXT NOT NULL UNIQUE,
  kind      TEXT,
  last_scan INTEGER                       -- id of the last complete scan
) STRICT;

-- One row per scan run of a source. root is the canonical scan root
-- (raw path bytes) or NULL when the scan covers the whole source.
CREATE TABLE scans (
  id          INTEGER PRIMARY KEY,
  source_id   INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  root        BLOB,
  started_at  TEXT NOT NULL,
  finished_at TEXT,
  status      TEXT NOT NULL               -- 'running' | 'complete' | 'aborted'
) STRICT;
CREATE INDEX scans_source ON scans(source_id);

CREATE TABLE files (
  id        INTEGER PRIMARY KEY,
  source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  path      BLOB NOT NULL,                -- raw OsStr bytes, or a remote object key
  size      INTEGER NOT NULL,
  mtime_ns  INTEGER,
  dev       INTEGER,
  inode     INTEGER,
  mime      TEXT,
  object_id TEXT,                         -- provider object id, when the source has one
  provenance TEXT,                        -- 'live' | 'takeout:<date>' | 'exporter:<tool>'
  meta      TEXT,                         -- JSON object of extra metadata (Takeout sidecar), or NULL
  seen_scan INTEGER NOT NULL,             -- last scan that saw it (pruning)
  UNIQUE (source_id, path)
) STRICT;
CREATE INDEX files_size ON files(size);

-- Rowid table on purpose: Turso rejects indexes on WITHOUT ROWID tables.
CREATE TABLE hashes (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  algo    TEXT NOT NULL,                  -- 'blake3' | 'md5' | ...
  value   BLOB NOT NULL,                  -- lowercase hex digest as bytes
  PRIMARY KEY (file_id, algo)
) STRICT;
CREATE INDEX hashes_value ON hashes(algo, value);

-- Capture time and camera of a photo or video, read from its EXIF or
-- QuickTime metadata during the scan (src/media). At most one per file;
-- replaced with the file's hashes on every upsert. time is the wall clock
-- 'YYYY-MM-DDTHH:MM:SS' for images, the UTC instant '...Z' for videos;
-- subsec holds the sub-second digits (trailing zeros removed). Grouped by
-- src/similarity into the plan's review section, never acted on.
CREATE TABLE captures (
  file_id    INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
  kind       TEXT NOT NULL,               -- 'image' | 'video'
  time       TEXT NOT NULL,
  subsec     TEXT,
  utc_offset TEXT,                        -- OffsetTimeOriginal ('+02:00')
  make       TEXT,
  model      TEXT,
  serial     TEXT                         -- BodySerialNumber
) STRICT;
CREATE INDEX captures_time ON captures(time);

-- Perceptual hash (src/similarity/phash.rs) of an image content, keyed by
-- the content's BLAKE3 digest, so identical copies (in any source) are
-- hashed once and rescans reuse the row. Not tied to files rows: kept when
-- files go away (a cache; deleting the index drops it). profile names the
-- algorithm, sizes, filter and crate versions; hashes of different
-- profiles are never compared. phash is 16 lowercase hex digits, NULL when
-- the image could not be decoded (error says why; not retried until the
-- content or the profile changes). width/height of the oriented image.
CREATE TABLE phashes (
  blake3  BLOB NOT NULL,                  -- lowercase hex digest as bytes, as hashes.value
  profile TEXT NOT NULL,
  phash   TEXT,
  width   INTEGER,
  height  INTEGER,
  error   TEXT,
  PRIMARY KEY (blake3, profile)
) STRICT;

-- BLAKE3 digest of a content known by another digest: learned when a file
-- of a source that lists no BLAKE3 (an rclone remote with phash = true) is
-- downloaded for its perceptual hash. Lets rescans find the phash without
-- downloading again, and tells byte-identical copies apart from similar
-- ones across sources. A cache like phashes.
CREATE TABLE content_aliases (
  algo   TEXT NOT NULL,                   -- 'md5' | 'sha1' | ...
  value  BLOB NOT NULL,                   -- lowercase hex digest as bytes
  size   INTEGER NOT NULL,
  blake3 BLOB NOT NULL,
  PRIMARY KEY (algo, value, size)
) STRICT;
