use anyhow::{Result, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream;
use tracing::{debug, info, warn};

use crate::config::SmugMugConfig;
use crate::storage::smugmug::SOURCE_NAME;
use crate::storage::{Caps, Entry, EntryStream, HashKind, Reader, Source};

/// Mock SmugMug source for testing without real API credentials. Retired
/// with the raw client in plan 002 P6.
pub struct MockSmugMugSource;

impl MockSmugMugSource {
    /// The mock ignores the credentials; the config parameter keeps the
    /// constructor interchangeable with the real strategy.
    pub fn new(_config: SmugMugConfig) -> Result<Self> {
        info!("Creating MOCK SmugMug strategy (no real API calls will be made)");
        Ok(Self)
    }

    /// Generate mock albums with realistic data
    fn generate_mock_albums(&self) -> Vec<MockAlbum> {
        vec![
            MockAlbum {
                name: "Family Vacation 2024".to_string(),
                key: "album_001".to_string(),
                image_count: 5,
            },
            MockAlbum {
                name: "Birthday Party".to_string(),
                key: "album_002".to_string(),
                image_count: 3,
            },
            MockAlbum {
                name: "Nature Photography".to_string(),
                key: "album_003".to_string(),
                image_count: 8,
            },
        ]
    }

    /// Generate mock images for an album
    fn generate_mock_images(&self, album: &MockAlbum) -> Vec<MockImage> {
        (0..album.image_count)
            .map(|i| MockImage {
                key: format!("{}_{:03}", album.key, i),
                size: 1024 * (100 + i as u64 * 50), // Varying sizes
                md5: format!("{:032x}", i * 12345), // Fake but consistent hash
                last_updated: format!("2024-{:02}-{:02}T00:00:00Z", (i % 12) + 1, (i % 28) + 1),
            })
            .collect()
    }

    /// The fixed mock library as entries.
    fn mock_entries(&self) -> Vec<Entry> {
        warn!("MOCK MODE: simulated SmugMug listing (no real API calls)");
        let albums = self.generate_mock_albums();
        let mut entries = Vec::new();
        for album in &albums {
            debug!(
                "MOCK: Processing album: {} (key: {})",
                album.name, album.key
            );
            for image in self.generate_mock_images(album) {
                let key = format!("smugmug:{}:{}", album.key, image.key);
                let mut entry =
                    Entry::new(SOURCE_NAME, key, image.size).with_hash(HashKind::Md5, image.md5);
                entry.id = Some(image.key);
                entry.mime = Some("image".to_string());
                entry.mtime = image.last_updated.parse::<jiff::Timestamp>().ok();
                entries.push(entry);
            }
        }
        warn!(
            "MOCK MODE: {} albums, {} images (no real data fetched)",
            albums.len(),
            entries.len()
        );
        entries
    }
}

#[async_trait]
impl Source for MockSmugMugSource {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn kind(&self) -> &'static str {
        "smugmug"
    }

    fn caps(&self) -> Caps {
        Caps {
            hashes: vec![HashKind::Md5],
            ..Caps::default()
        }
    }

    fn list(&self) -> EntryStream<'_> {
        stream::iter(self.mock_entries().into_iter().map(Ok)).boxed()
    }

    async fn open(&self, _path: &[u8]) -> Result<Reader> {
        bail!("the mock SmugMug source has no content")
    }
}

#[derive(Debug)]
struct MockAlbum {
    name: String,
    key: String,
    image_count: usize,
}

#[derive(Debug)]
struct MockImage {
    key: String,
    size: u64,
    md5: String,
    last_updated: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use crate::storage::scan_source;

    fn create_mock_config() -> SmugMugConfig {
        SmugMugConfig {
            api_key: "mock_key".to_string(),
            api_secret: "mock_secret".to_string(),
            access_token: "mock_token".to_string(),
            access_token_secret: "mock_token_secret".to_string(),
            user_nickname: Some("mock_user".to_string()),
            mock_mode: true, // Always true for mock config
        }
    }

    #[tokio::test]
    async fn test_mock_smugmug_scan() {
        let source = MockSmugMugSource::new(create_mock_config()).unwrap();
        let db = DB::open_in_memory().unwrap();

        let report = scan_source(&source, &db).await.unwrap();
        assert_eq!(report.entries, 16); // 5 + 3 + 8 images

        let bucket = db.bucket("smugmug").unwrap();
        assert_eq!(bucket.count().unwrap(), 16);
        assert_eq!(bucket.kind().unwrap().as_deref(), Some("smugmug"));
    }

    #[test]
    fn test_mock_album_generation() {
        let config = create_mock_config();
        let strategy = MockSmugMugSource::new(config).unwrap();

        let albums = strategy.generate_mock_albums();
        assert_eq!(albums.len(), 3);
        assert_eq!(albums[0].name, "Family Vacation 2024");
        assert_eq!(albums[0].image_count, 5);
    }

    #[test]
    fn test_mock_image_generation() {
        let config = create_mock_config();
        let strategy = MockSmugMugSource::new(config).unwrap();

        let album = MockAlbum {
            name: "Test Album".to_string(),
            key: "test_001".to_string(),
            image_count: 3,
        };

        let images = strategy.generate_mock_images(&album);
        assert_eq!(images.len(), 3);

        // Verify each image has unique properties
        for image in &images {
            assert!(image.size > 0);
            assert!(!image.md5.is_empty());
        }
    }
}
