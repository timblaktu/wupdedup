//! Raw SmugMug API v2 client behind the [`Source`] trait.
//!
//! Retired in plan 002 P6 in favour of rclone's SmugMug backend; kept
//! working until then. OAuth 1.0a signing was never implemented, so real
//! requests fail with an error (never with made-up data).

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream;
use reqwest::{Client, header};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::SmugMugConfig;
use crate::storage::{Caps, Entry, EntryStream, HashKind, Reader, Source};

#[derive(Debug, Serialize, Deserialize)]
pub struct AlbumImage {
    pub id: String,
    pub filename: String,
    pub caption: Option<String>,
    pub keywords: Option<Vec<String>>,
    pub md5: Option<String>,
    pub size: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub last_updated: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub url_path: String,
    pub image_count: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SmugMugResponse<T> {
    pub response: T,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AlbumsResponse {
    pub albums: Vec<Album>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ImagesResponse {
    pub images: Vec<AlbumImage>,
}

const API_BASE: &str = "https://api.smugmug.com/api/v2";

pub struct SmugMugSource {
    config: SmugMugConfig,
    client: Client,
    base_url: String,
}

impl SmugMugSource {
    pub fn new(config: SmugMugConfig) -> Result<Self> {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json"),
        );

        let client = Client::builder()
            .default_headers(headers)
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to create HTTP client: {}", e))?;

        Ok(Self {
            config,
            client,
            base_url: API_BASE.to_string(),
        })
    }

    async fn authenticate(&self) -> Result<String> {
        // OAuth 1.0a authentication for SmugMug
        // This is a simplified version - real implementation would need proper OAuth signing
        warn!("SmugMug OAuth authentication not fully implemented - using placeholder token");
        Ok(format!("Bearer {}", self.config.access_token))
    }

    async fn fetch_albums(&self, auth_token: &str) -> Result<Vec<Album>> {
        let url = format!("{}/user/{}/albums", self.base_url, self.config.api_key);

        let response = self
            .client
            .get(&url)
            .header(header::AUTHORIZATION, auth_token)
            .send()
            .await?;

        if !response.status().is_success() {
            anyhow::bail!("Failed to fetch albums: {}", response.status());
        }

        let data: SmugMugResponse<AlbumsResponse> = response.json().await?;
        Ok(data.response.albums)
    }

    async fn fetch_images(&self, auth_token: &str, album_id: &str) -> Result<Vec<AlbumImage>> {
        let url = format!("{}/album/{}/images", self.base_url, album_id);

        let response = self
            .client
            .get(&url)
            .header(header::AUTHORIZATION, auth_token)
            .send()
            .await?;

        if !response.status().is_success() {
            anyhow::bail!(
                "Failed to fetch images for album {}: {}",
                album_id,
                response.status()
            );
        }

        let data: SmugMugResponse<ImagesResponse> = response.json().await?;
        Ok(data.response.images)
    }

    /// Every image of every album, or the first error. All or nothing: a
    /// partial SmugMug listing is never handed to the scan loop as complete.
    async fn list_all(&self) -> Result<Vec<Entry>> {
        info!("Starting SmugMug scan");
        let auth_token = self.authenticate().await?;
        debug!("SmugMug authentication completed");

        // Errors are returned, never replaced by made-up data: fabricated
        // entries in the real bucket create fake duplicates.
        let albums = self
            .fetch_albums(&auth_token)
            .await
            .context("Failed to fetch SmugMug albums")?;
        info!("Found {} SmugMug albums", albums.len());

        let mut entries = Vec::new();
        for album in &albums {
            debug!("Processing album: {} ({})", album.name, album.id);
            let images = self
                .fetch_images(&auth_token, &album.id)
                .await
                .with_context(|| format!("Failed to fetch images for album {}", album.id))?;
            debug!("Found {} images in album {}", images.len(), album.name);

            // An image without an MD5 gets no digest: a shared placeholder
            // would put all of them in one duplicate group.
            for image in images {
                let key = format!("smugmug:{}:{}", album.id, image.id);
                let mut entry = Entry::new(SOURCE_NAME, key, image.size.unwrap_or(0));
                entry.id = Some(image.id);
                entry.mime = Some("image/jpeg".to_string()); // Assume JPEG for now
                if let Some(md5) = image.md5 {
                    entry.hashes.insert(HashKind::Md5, md5);
                }
                entries.push(entry);
            }
        }
        info!(
            "SmugMug listing complete: {} albums, {} images",
            albums.len(),
            entries.len()
        );
        Ok(entries)
    }
}

/// Bucket name of the SmugMug source.
pub const SOURCE_NAME: &str = "smugmug";

#[async_trait]
impl Source for SmugMugSource {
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
        stream::once(self.list_all())
            .flat_map(|result| match result {
                Ok(entries) => stream::iter(entries.into_iter().map(Ok)).boxed(),
                Err(e) => stream::iter([Err(e)]).boxed(),
            })
            .boxed()
    }

    async fn open(&self, _path: &[u8]) -> Result<Reader> {
        bail!("the raw SmugMug client cannot download files")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use crate::storage::scan_source;

    fn create_test_config() -> SmugMugConfig {
        SmugMugConfig {
            api_key: "test_key".to_string(),
            api_secret: "test_secret".to_string(),
            access_token: "test_access_token".to_string(),
            access_token_secret: "test_access_secret".to_string(),
            user_nickname: Some("test_user".to_string()),
            mock_mode: false,
        }
    }

    #[test]
    fn test_smugmug_strategy_creation() {
        let config = create_test_config();
        let strategy = SmugMugSource::new(config.clone()).unwrap();

        assert_eq!(strategy.name(), "smugmug");
        // Config no longer has URL field - SmugMug uses fixed API endpoint
        assert_eq!(strategy.config.api_key, config.api_key);
    }

    /// Local HTTP server that answers every request with `status_line` and
    /// an empty body. Keeps the tests off the network.
    fn local_server(status_line: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        format!("http://{addr}/api/v2")
    }

    fn local_strategy(base_url: String) -> SmugMugSource {
        SmugMugSource {
            config: create_test_config(),
            client: Client::builder().no_proxy().build().unwrap(),
            base_url,
        }
    }

    #[tokio::test]
    async fn test_smugmug_scan_error_is_returned_not_mocked() {
        let db = DB::open_in_memory().unwrap();
        let source = local_strategy(local_server("401 Unauthorized"));

        let err = scan_source(&source, &db).await.unwrap_err();
        assert!(format!("{err:#}").contains("401"), "{err:#}");

        // Nothing fabricated in the bucket.
        assert_eq!(db.bucket("smugmug").unwrap().count().unwrap(), 0);
    }

    #[tokio::test]
    async fn test_smugmug_scan_connection_error_is_returned() {
        // Bind and drop a listener to get a local port nothing listens on.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let db = DB::open_in_memory().unwrap();
        let source = local_strategy(format!("http://127.0.0.1:{port}/api/v2"));

        assert!(scan_source(&source, &db).await.is_err());
        assert_eq!(db.bucket("smugmug").unwrap().count().unwrap(), 0);
    }

    #[test]
    fn test_smugmug_config_with_mock_mode() {
        let mut config = create_test_config();

        // Test mock mode enabled
        config.mock_mode = true;
        let strategy = SmugMugSource::new(config.clone()).unwrap();
        assert!(strategy.config.mock_mode);

        // Test mock mode disabled
        config.mock_mode = false;
        let strategy = SmugMugSource::new(config.clone()).unwrap();
        assert!(!strategy.config.mock_mode);
    }

    #[test]
    fn test_smugmug_config_with_user_nickname() {
        let mut config = create_test_config();

        // Test with user nickname
        config.user_nickname = Some("photographer".to_string());
        let strategy = SmugMugSource::new(config.clone()).unwrap();
        assert_eq!(
            strategy.config.user_nickname,
            Some("photographer".to_string())
        );

        // Test without user nickname
        config.user_nickname = None;
        let strategy = SmugMugSource::new(config.clone()).unwrap();
        assert_eq!(strategy.config.user_nickname, None);
    }

    #[test]
    fn test_smugmug_config_validation() {
        let config = create_test_config();

        // Test that config is valid
        assert!(config.valid().unwrap());
        assert!(config.specified());

        // Test with empty credentials (should be invalid)
        let mut invalid_config = config.clone();
        invalid_config.api_key = "".to_string();
        assert!(!invalid_config.specified());
        assert!(invalid_config.valid().is_err());
    }
}
