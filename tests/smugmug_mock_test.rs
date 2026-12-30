use anyhow::Result;
use tempfile::tempdir;
use wupdedup::config::{Config, SmugMugConfig};
use wupdedup::db::DB;
use wupdedup::storage::smugmug_mock::MockSmugMugSource;
use wupdedup::storage::{load_sources, scan_source};

#[tokio::test]
async fn test_smugmug_mock_scan_integration() -> Result<()> {
    // Create test configuration with mock mode enabled
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("test.db");

    let config = Config {
        log_level: "info".to_string(),
        db_file: db_path.to_str().unwrap().to_string(),
        journal_file: None,
        profile: Default::default(),
        local: None,
        smugmug: Some(SmugMugConfig {
            api_key: "mock".to_string(),
            api_secret: "mock".to_string(),
            access_token: "mock".to_string(),
            access_token_secret: "mock".to_string(),
            user_nickname: Some("test_user".to_string()),
            mock_mode: true, // Enable mock mode
        }),
        rclone: Vec::new(),
        archive: Vec::new(),
        similarity: Default::default(),
    };

    // Load sources (should use the mock)
    let sources = load_sources(&config)?;
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name(), "smugmug");

    // Run the mock scan
    let db = DB::init(&config.db_file)?;
    let report = scan_source(sources[0].as_ref(), &db).await?;
    assert_eq!(report.entries, 16); // Total mock images

    // Verify data was stored
    let bucket = db.bucket("smugmug")?;
    let count = bucket.count()?;
    assert_eq!(count, 16);

    // Verify we can retrieve a specific mock image
    let all_items = bucket.all()?;
    assert!(!all_items.is_empty());

    // Rows are keyed by SmugMug album/image key and carry the MD5
    for row in all_items.iter() {
        assert!(row.key().starts_with("smugmug:"), "{}", row.key());
        assert!(row.hash("md5").is_some_and(|h| !h.is_empty()));
        assert!(row.size > 0);
    }

    Ok(())
}

#[tokio::test]
async fn test_smugmug_mock_produces_consistent_data() -> Result<()> {
    // Create two separate mock instances
    let config = SmugMugConfig {
        api_key: "test".to_string(),
        api_secret: "test".to_string(),
        access_token: "test".to_string(),
        access_token_secret: "test".to_string(),
        user_nickname: None,
        mock_mode: true,
    };

    let temp_dir1 = tempdir()?;
    let temp_dir2 = tempdir()?;

    // Two scans into separate indexes
    let db1 = DB::init(temp_dir1.path().join("db1.db").to_str().unwrap())?;
    scan_source(&MockSmugMugSource::new(config.clone())?, &db1).await?;
    let db2 = DB::init(temp_dir2.path().join("db2.db").to_str().unwrap())?;
    scan_source(&MockSmugMugSource::new(config)?, &db2).await?;

    // Both should produce identical rows
    let rows1 = db1.bucket("smugmug")?.all()?;
    assert_eq!(rows1.len(), 16);
    assert_eq!(rows1, db2.bucket("smugmug")?.all()?);

    Ok(())
}

#[test]
fn test_smugmug_mock_mode_config_validation() {
    // Mock mode should pass validation even with empty credentials
    let config = SmugMugConfig {
        api_key: "".to_string(),
        api_secret: "".to_string(),
        access_token: "".to_string(),
        access_token_secret: "".to_string(),
        user_nickname: None,
        mock_mode: true,
    };

    assert!(config.valid().is_ok());

    // Without mock mode, empty credentials should fail
    let config_no_mock = SmugMugConfig {
        mock_mode: false,
        ..config
    };

    assert!(config_no_mock.valid().is_err());
}
