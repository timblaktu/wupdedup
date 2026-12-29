//! Content digests: the algorithm names shared by every source and the
//! one-pass multi-hash used for local files.

use anyhow::Result;
use md5::{Digest, Md5};
use sha1::Sha1;
use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::Path;

/// A digest algorithm. Names (`as_str`) are the ones rclone uses in
/// `lsjson --hash` output, so provider hashes and local hashes share keys in
/// the index's `hashes.algo` column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HashKind {
    Blake3,
    Md5,
    Sha1,
    Sha256,
    /// Any other algorithm by its lowercase name (quickxor, dropbox, crc32,
    /// ...): stored and compared, never computed locally.
    Other(String),
}

impl HashKind {
    pub fn as_str(&self) -> &str {
        match self {
            HashKind::Blake3 => "blake3",
            HashKind::Md5 => "md5",
            HashKind::Sha1 => "sha1",
            HashKind::Sha256 => "sha256",
            HashKind::Other(name) => name,
        }
    }

    /// Parse an algorithm name (case-insensitive).
    pub fn parse(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "blake3" => HashKind::Blake3,
            "md5" => HashKind::Md5,
            "sha1" => HashKind::Sha1,
            "sha256" => HashKind::Sha256,
            other => HashKind::Other(other.to_string()),
        }
    }
}

impl fmt::Display for HashKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lowercase hex digests by algorithm.
pub type Hashes = BTreeMap<HashKind, String>;

/// Algorithms `LocalSource` computes for every file.
pub const LOCAL_HASHES: [HashKind; 3] = [HashKind::Blake3, HashKind::Md5, HashKind::Sha1];

/// Lowercase hex of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    use fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Size of the read buffer for hashing.
const CHUNK: usize = 1 << 16;

/// All of [`LOCAL_HASHES`] (BLAKE3, MD5, SHA-1) of `reader`, in one read
/// pass. MD5 is the slowest of the three; BLAKE3 and SHA-1 add little.
pub fn hash_all(mut reader: impl Read) -> Result<Hashes> {
    let mut blake3 = blake3::Hasher::new();
    let mut md5 = Md5::new();
    let mut sha1 = Sha1::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let chunk = &buffer[..n];
        blake3.update(chunk);
        md5.update(chunk);
        sha1.update(chunk);
    }
    Ok(Hashes::from([
        (HashKind::Blake3, blake3.finalize().to_hex().to_string()),
        (HashKind::Md5, to_hex(&md5.finalize())),
        (HashKind::Sha1, to_hex(&sha1.finalize())),
    ]))
}

/// [`hash_all`] of the file at `path`.
pub fn hash_all_file(path: &Path) -> Result<Hashes> {
    hash_all(std::fs::File::open(path)?)
}

/// BLAKE3 of the file at `path`, as lowercase hex. The safety gate re-hashes
/// with this alone.
pub fn blake3_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_all_known_vectors() {
        let h = hash_all(&b"abc"[..]).unwrap();
        assert_eq!(h[&HashKind::Md5], "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            h[&HashKind::Sha1],
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            h[&HashKind::Blake3],
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        assert_eq!(h.len(), LOCAL_HASHES.len());
    }

    #[test]
    fn test_hash_all_spans_chunks() {
        // Larger than one read buffer: the chunked digests equal one-shot ones.
        let data: Vec<u8> = (0..(CHUNK * 3 + 17)).map(|i| (i % 251) as u8).collect();
        let h = hash_all(&data[..]).unwrap();
        assert_eq!(h[&HashKind::Md5], to_hex(&Md5::digest(&data)));
        assert_eq!(h[&HashKind::Sha1], to_hex(&Sha1::digest(&data)));
        assert_eq!(h[&HashKind::Blake3], blake3::hash(&data).to_hex().as_str());
    }

    #[test]
    fn test_blake3_file_matches_hash_all() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, b"content").unwrap();
        assert_eq!(
            blake3_file(&p).unwrap(),
            hash_all_file(&p).unwrap()[&HashKind::Blake3]
        );
    }

    #[test]
    fn test_hash_kind_names_round_trip() {
        for kind in [
            HashKind::Blake3,
            HashKind::Md5,
            HashKind::Sha1,
            HashKind::Sha256,
            HashKind::Other("quickxor".into()),
        ] {
            assert_eq!(HashKind::parse(kind.as_str()), kind);
        }
        assert_eq!(HashKind::parse("MD5"), HashKind::Md5);
    }
}
