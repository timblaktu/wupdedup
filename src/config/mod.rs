use anyhow::Result;
use config::{Config as ConfigBuilder, Environment, File, Map};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::debug;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    pub log_level: String,
    pub db_file: String,
    /// Action journal written by `apply` (a separate SQLite file that
    /// survives deleting the index). None: [`Config::journal_path`]'s
    /// default, `<db_file>.journal.db`.
    #[serde(default)]
    pub journal_file: Option<String>,
    pub profile: ProfileConfig,
    pub local: Option<LocalConfig>,
    /// rclone remotes to scan, one `[[rclone]]` table each.
    #[serde(default)]
    pub rclone: Vec<RcloneConfig>,
    /// Zip archives to scan (Google Takeout, exporter zips), one
    /// `[[archive]]` table each. Always read-only.
    #[serde(default)]
    pub archive: Vec<ArchiveConfig>,
    /// Similar-file review (`[similarity]`).
    #[serde(default)]
    pub similarity: SimilarityConfig,
}

/// Settings of the plan's similar-file review (never acted on).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SimilarityConfig {
    /// Largest Hamming distance (bits of 64) between the perceptual hashes
    /// of two images listed as similar. Default
    /// [`crate::similarity::DEFAULT_PHASH_THRESHOLD`]; at most
    /// [`crate::similarity::MAX_PHASH_THRESHOLD`]; 0 lists only images
    /// with equal hashes.
    #[serde(default = "default_phash_threshold")]
    pub phash_threshold: u32,
}

fn default_phash_threshold() -> u32 {
    crate::similarity::DEFAULT_PHASH_THRESHOLD
}

impl Default for SimilarityConfig {
    fn default() -> Self {
        Self {
            phash_threshold: default_phash_threshold(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ProfileConfig {
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LocalConfig {
    pub root_path: PathBuf,
}

impl LocalConfig {
    pub fn specified(&self) -> bool {
        true
    }

    pub fn valid(&self) -> Result<bool> {
        if !self.root_path.exists() {
            anyhow::bail!("LocalConfig.root_path does not exist: {:?}", self.root_path);
        }
        if !self.root_path.is_dir() {
            anyhow::bail!(
                "LocalConfig.root_path is not a directory: {:?}",
                self.root_path
            );
        }
        Ok(true)
    }
}

/// One remote scanned through rclone. rclone holds the credentials (in its
/// own config file); wupdedup stores none.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RcloneConfig {
    /// Bucket name in the index.
    pub name: String,
    /// rclone path to list: `remote:`, `remote:dir`, `:local:/dir`.
    pub remote: String,
    /// Digests to list (rclone names: md5, sha1, quickxor, ...). Empty:
    /// the first of md5, sha1, sha256 the backend supports.
    #[serde(default)]
    pub hash_types: Vec<String>,
    /// rclone config file (default: rclone's own, e.g.
    /// `~/.config/rclone/rclone.conf`).
    #[serde(default)]
    pub config_file: Option<PathBuf>,
    /// Allow `apply` to delete and move files on this remote. Default
    /// false: actions on the remote are refused.
    #[serde(default)]
    pub read_write: bool,
    /// Download each new image (jpg, png, gif, webp, bmp, tiff) once during
    /// scans to compute its perceptual hash for similar-image review.
    /// Default false: remote images are only compared by digest. Costs one
    /// full download per new content; files listed without a digest are
    /// never downloaded for it.
    #[serde(default)]
    pub phash: bool,
    /// rclone `--exclude` patterns, passed only to this source's listing
    /// (`["/Personal Vault/**"]` for OneDrive). A directory pattern (`**`
    /// or a trailing `/`) turns off rclone's fast ListR listing for this
    /// source: avoid it on Google Drive.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// More rclone flags for every rclone call of this source
    /// (`["--drive-skip-shortcuts", "--checkers", "16"]`). Filter and log
    /// flags are refused: use `exclude`.
    #[serde(default)]
    pub extra_args: Vec<String>,
}

/// One zip archive (a Google Takeout part, an exporter's zip). Exactly one
/// of `path` (a local zip, read with a Rust zip reader) and `remote` (a zip
/// in a cloud, listed through rclone's `:archive:` backend) is set. Archive
/// sources are never changed: no plan or apply action touches their files.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ArchiveConfig {
    /// Bucket name in the index. The parts of one Takeout export
    /// (`takeout-...-001.zip`, `-002.zip`, ...) may share one name.
    pub name: String,
    /// A local zip file.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// The rclone path of a zip (`gdrive:Takeout/takeout-...-001.zip`); the
    /// `:archive:` prefix is added when missing.
    #[serde(default)]
    pub remote: Option<String>,
    /// Provenance label of every file in the archive: `takeout`,
    /// `takeout:<date>` or `exporter:<tool>`. Default `takeout`; a
    /// `takeout` label without a date gets the date from the zip's name
    /// (`takeout-20240115T...-001.zip`), else from the zip's mtime.
    #[serde(default)]
    pub provenance: Option<String>,
    /// `remote` only: digests to list (the `:archive:` backend offers
    /// crc32 only). Empty: whatever the backend offers.
    #[serde(default)]
    pub hash_types: Vec<String>,
    /// `remote` only: the rclone config file (default: rclone's own).
    #[serde(default)]
    pub config_file: Option<PathBuf>,
}

/// Index file used when neither the CLI, the environment nor a config
/// file names one.
pub const DEFAULT_DB_FILE: &str = "wupdedup.db";

/// Prefix of environment variables read by [`Config::load`].
pub const ENV_PREFIX: &str = "WUPDEDUP";

impl Config {
    /// The journal file: `journal_file` when set, else `<db_file>.journal.db`.
    pub fn journal_path(&self) -> PathBuf {
        match &self.journal_file {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(format!("{}.journal.db", self.db_file)),
        }
    }

    /// Load the configuration, lowest precedence first: built-in defaults,
    /// `config.{toml,yaml,json,...}`, `config.local.*` (both optional, in
    /// the current directory), then `WUPDEDUP_*` environment variables
    /// (after loading `.env` from the current directory, if present). CLI
    /// options are applied on top by the caller.
    ///
    /// Environment keys use `_` after the prefix and `__` between nesting
    /// levels: `WUPDEDUP_DB_FILE` -> `db_file`,
    /// `WUPDEDUP_LOCAL__ROOT_PATH` -> `local.root_path`.
    pub fn load() -> Result<Self> {
        if Path::new(".env").exists() {
            dotenvy::dotenv().ok();
        }
        Self::load_from(Path::new("."), None)
    }

    /// [`Config::load`] without the `.env` step, reading config files from
    /// `dir`. `env` replaces the process environment when given (for tests).
    pub fn load_from(dir: &Path, env: Option<Map<String, String>>) -> Result<Self> {
        debug!("Loading configuration from {}", dir.display());

        let builder = ConfigBuilder::builder()
            .set_default("log_level", "info")?
            .set_default("db_file", DEFAULT_DB_FILE)?
            .set_default("profile.enabled", false)?
            .add_source(File::from(dir.join("config")).required(false))
            .add_source(File::from(dir.join("config.local")).required(false))
            .add_source(
                Environment::with_prefix(ENV_PREFIX)
                    .prefix_separator("_")
                    .separator("__")
                    .try_parsing(true)
                    .source(env),
            );

        let built = builder.build()?;
        if built.get::<config::Value>("smugmug").is_ok() {
            anyhow::bail!(
                "a [smugmug] section (or WUPDEDUP_SMUGMUG__* variable) is set, but the built-in \
                 SmugMug client was removed: SmugMug is now an rclone remote. Remove it and add \
                 [[rclone]] name = \"smugmug\" remote = \"smugmug:\" (see docs/DRY-RUN.md)"
            );
        }
        let settings: Config = built.try_deserialize()?;

        debug!("Configuration loaded: {:?}", settings);
        Ok(settings)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            log_level: "info".to_string(),
            db_file: DEFAULT_DB_FILE.to_string(),
            journal_file: None,
            profile: ProfileConfig::default(),
            local: None,
            rclone: Vec::new(),
            archive: Vec::new(),
            similarity: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.log_level, "info");
        assert_eq!(config.db_file, DEFAULT_DB_FILE);
        assert!(!config.profile.enabled);
        assert!(config.local.is_none());
        assert!(config.rclone.is_empty());
        assert_eq!(
            config.journal_path(),
            PathBuf::from("wupdedup.db.journal.db")
        );
    }

    #[test]
    fn test_journal_file_overrides_the_default_path() {
        let dir = TempDir::new().unwrap();
        let config = Config::load_from(
            dir.path(),
            env(&[("WUPDEDUP_JOURNAL_FILE", "/j/actions.db")]),
        )
        .unwrap();
        assert_eq!(config.journal_path(), PathBuf::from("/j/actions.db"));
    }

    #[test]
    fn test_profile_config_default() {
        let profile = ProfileConfig::default();
        assert!(!profile.enabled);
    }

    #[test]
    fn test_local_config_validation() {
        let temp_dir = TempDir::new().unwrap();
        let valid_path = temp_dir.path().to_path_buf();

        let local_config = LocalConfig {
            root_path: valid_path.clone(),
        };

        assert!(local_config.specified());
        assert!(local_config.valid().unwrap());

        // Test with non-existent path
        let invalid_config = LocalConfig {
            root_path: PathBuf::from("/nonexistent/path"),
        };
        assert!(invalid_config.valid().is_err());

        // Test with file instead of directory
        let file_path = valid_path.join("test.txt");
        std::fs::write(&file_path, "test").unwrap();
        let file_config = LocalConfig {
            root_path: file_path,
        };
        assert!(file_config.valid().is_err());
    }

    fn env(pairs: &[(&str, &str)]) -> Option<Map<String, String>> {
        Some(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    #[test]
    fn test_load_defaults_without_files_or_env() {
        let dir = TempDir::new().unwrap();
        let config = Config::load_from(dir.path(), env(&[])).unwrap();
        assert_eq!(config.log_level, "info");
        assert_eq!(config.db_file, DEFAULT_DB_FILE);
        assert!(!config.profile.enabled);
        assert!(config.local.is_none());
        assert_eq!(
            config.similarity.phash_threshold,
            crate::similarity::DEFAULT_PHASH_THRESHOLD
        );
    }

    #[test]
    fn test_load_config_file_and_local_override() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "log_level = \"debug\"\ndb_file = \"from-file.db\"\n\n[profile]\nenabled = true\n\n[local]\nroot_path = \"/data\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.local.toml"),
            "db_file = \"from-local.db\"\n",
        )
        .unwrap();

        let config = Config::load_from(dir.path(), env(&[])).unwrap();
        assert_eq!(config.log_level, "debug");
        assert_eq!(config.db_file, "from-local.db");
        assert!(config.profile.enabled);
        assert_eq!(config.local.unwrap().root_path, PathBuf::from("/data"));
    }

    #[test]
    fn test_load_rclone_remotes_from_file() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[[rclone]]\nname = \"gdrive\"\nremote = \"gdrive:Photos\"\n\n\
             [[rclone]]\nname = \"nas\"\nremote = \"nas:\"\nhash_types = [\"md5\", \"sha1\"]\n\
             config_file = \"/etc/rclone.conf\"\nread_write = true\nphash = true\n\
             exclude = [\"/Personal Vault/**\"]\nextra_args = [\"--checkers\", \"16\"]\n\n\
             [similarity]\nphash_threshold = 5\n",
        )
        .unwrap();
        let config = Config::load_from(dir.path(), env(&[])).unwrap();
        assert_eq!(
            config.rclone,
            vec![
                RcloneConfig {
                    name: "gdrive".into(),
                    remote: "gdrive:Photos".into(),
                    hash_types: vec![],
                    config_file: None,
                    read_write: false,
                    phash: false,
                    exclude: vec![],
                    extra_args: vec![],
                },
                RcloneConfig {
                    name: "nas".into(),
                    remote: "nas:".into(),
                    hash_types: vec!["md5".into(), "sha1".into()],
                    config_file: Some(PathBuf::from("/etc/rclone.conf")),
                    read_write: true,
                    phash: true,
                    exclude: vec!["/Personal Vault/**".into()],
                    extra_args: vec!["--checkers".into(), "16".into()],
                },
            ]
        );
        assert_eq!(config.similarity.phash_threshold, 5);
    }

    #[test]
    fn test_load_archives_from_file() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[[archive]]\nname = \"takeout\"\npath = \"/data/takeout-20240115T101010Z-001.zip\"\n\n\
             [[archive]]\nname = \"cloud-takeout\"\nremote = \"gdrive:Takeout/t.zip\"\n\
             provenance = \"exporter:osxphotos\"\n",
        )
        .unwrap();
        let config = Config::load_from(dir.path(), env(&[])).unwrap();
        assert_eq!(
            config.archive,
            vec![
                ArchiveConfig {
                    name: "takeout".into(),
                    path: Some(PathBuf::from("/data/takeout-20240115T101010Z-001.zip")),
                    remote: None,
                    provenance: None,
                    hash_types: vec![],
                    config_file: None,
                },
                ArchiveConfig {
                    name: "cloud-takeout".into(),
                    path: None,
                    remote: Some("gdrive:Takeout/t.zip".into()),
                    provenance: Some("exporter:osxphotos".into()),
                    hash_types: vec![],
                    config_file: None,
                },
            ]
        );
    }

    #[test]
    fn test_load_env_overrides_files_and_reaches_nested_keys() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "db_file = \"from-file.db\"\n",
        )
        .unwrap();

        let config = Config::load_from(
            dir.path(),
            env(&[
                ("WUPDEDUP_LOG_LEVEL", "warn"),
                ("WUPDEDUP_DB_FILE", "from-env.db"),
                ("WUPDEDUP_PROFILE__ENABLED", "true"),
                ("WUPDEDUP_LOCAL__ROOT_PATH", "/photos"),
                ("OTHER_DB_FILE", "ignored.db"),
            ]),
        )
        .unwrap();

        assert_eq!(config.log_level, "warn");
        assert_eq!(config.db_file, "from-env.db");
        assert!(config.profile.enabled);
        assert_eq!(config.local.unwrap().root_path, PathBuf::from("/photos"));
    }

    #[test]
    fn test_removed_smugmug_section_is_refused() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[smugmug]\napi_key = \"k\"\n",
        )
        .unwrap();
        let err = Config::load_from(dir.path(), env(&[])).unwrap_err();
        assert!(err.to_string().contains("[[rclone]]"), "{err}");

        let dir = TempDir::new().unwrap();
        let err =
            Config::load_from(dir.path(), env(&[("WUPDEDUP_SMUGMUG__API_KEY", "k")])).unwrap_err();
        assert!(err.to_string().contains("rclone remote"), "{err}");
    }
}
