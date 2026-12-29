use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::{Client, header};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::SmugMugConfig;
use crate::db::FileMetadata;
use crate::storage::{StorageStrategy, StorageStrategyContext};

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

pub struct SmugMugStrategy {
    config: SmugMugConfig,
    client: Client,
    base_url: String,
}

impl SmugMugStrategy {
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
}

#[async_trait]
impl StorageStrategy for SmugMugStrategy {
    async fn scan_tree(&self, context: &mut StorageStrategyContext) -> Result<()> {
        info!("Starting SmugMug scan");

        // Authenticate with SmugMug
        let auth_token = self.authenticate().await?;
        debug!("SmugMug authentication completed");

        // Fetch all albums. Errors are returned, never replaced by made-up
        // data: fabricated entries in the real bucket create fake duplicates.
        let albums = self
            .fetch_albums(&auth_token)
            .await
            .context("Failed to fetch SmugMug albums")?;

        info!("Found {} SmugMug albums", albums.len());
        context.node_count = albums.len();

        // Process each album
        let mut total_images = 0;
        for album in &albums {
            debug!("Processing album: {} ({})", album.name, album.id);

            let images = self
                .fetch_images(&auth_token, &album.id)
                .await
                .with_context(|| format!("Failed to fetch images for album {}", album.id))?;

            debug!("Found {} images in album {}", images.len(), album.name);

            // Store image metadata in the database
            if let Some(ref bucket) = context.bucket {
                for image in &images {
                    let key = format!("smugmug:{}:{}", album.id, image.id);
                    let file_info = FileInfo {
                        path: format!("{}/{}", album.url_path, image.filename),
                        size: image.size.unwrap_or(0),
                        hash: image.md5.clone().unwrap_or_default(),
                        mime_type: "image/jpeg".to_string(), // Assume JPEG for now
                        modified: image
                            .last_updated
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string()),
                    };

                    // Create metadata for indexing
                    // An image without an MD5 is not hash-indexed: a shared
                    // placeholder would put all of them in one duplicate group.
                    let metadata = FileMetadata {
                        hash: image.md5.clone(),
                        size: Some(file_info.size),
                        file_type: Some(file_info.mime_type.clone()),
                    };

                    let serialized = serde_json::to_vec(&file_info)?;
                    bucket.put_with_indexes(&key, &serialized, Some(metadata))?;
                }
            }

            total_images += images.len();
        }

        context.file_count = total_images;
        info!(
            "SmugMug scan complete: {} albums, {} images",
            albums.len(),
            total_images
        );

        Ok(())
    }

    fn name(&self) -> &str {
        "smugmug"
    }
}

// FileInfo struct for storing in database
#[derive(Debug, Serialize, Deserialize)]
struct FileInfo {
    path: String,
    size: u64,
    hash: String,
    mime_type: String,
    modified: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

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
        let strategy = SmugMugStrategy::new(config.clone()).unwrap();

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

    fn local_strategy(base_url: String) -> SmugMugStrategy {
        SmugMugStrategy {
            config: create_test_config(),
            client: Client::builder().no_proxy().build().unwrap(),
            base_url,
        }
    }

    #[tokio::test]
    async fn test_smugmug_scan_error_is_returned_not_mocked() {
        use crate::db::DB;
        use tempfile::tempdir;

        let temp_dir = tempdir().unwrap();
        let db = DB::init(temp_dir.path().join("test.db").to_str().unwrap()).unwrap();

        let strategy = Arc::new(local_strategy(local_server("401 Unauthorized")));
        let mut context = StorageStrategyContext::new(strategy, "smugmug".to_string());
        context.set_bucket(db.bucket("smugmug").unwrap());

        let err = context.scan_tree().await.unwrap_err();
        assert!(format!("{err:#}").contains("401"), "{err:#}");

        // Nothing fabricated in the bucket.
        assert_eq!(context.file_count, 0);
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
        let strategy = Arc::new(local_strategy(format!("http://127.0.0.1:{port}/api/v2")));
        let mut context = StorageStrategyContext::new(strategy, "smugmug".to_string());

        assert!(context.scan_tree().await.is_err());
        assert_eq!(context.file_count, 0);
    }

    #[test]
    fn test_smugmug_config_with_mock_mode() {
        let mut config = create_test_config();

        // Test mock mode enabled
        config.mock_mode = true;
        let strategy = SmugMugStrategy::new(config.clone()).unwrap();
        assert!(strategy.config.mock_mode);

        // Test mock mode disabled
        config.mock_mode = false;
        let strategy = SmugMugStrategy::new(config.clone()).unwrap();
        assert!(!strategy.config.mock_mode);
    }

    #[test]
    fn test_smugmug_config_with_user_nickname() {
        let mut config = create_test_config();

        // Test with user nickname
        config.user_nickname = Some("photographer".to_string());
        let strategy = SmugMugStrategy::new(config.clone()).unwrap();
        assert_eq!(
            strategy.config.user_nickname,
            Some("photographer".to_string())
        );

        // Test without user nickname
        config.user_nickname = None;
        let strategy = SmugMugStrategy::new(config.clone()).unwrap();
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
