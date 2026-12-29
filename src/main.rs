use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use tracing::{debug, error, info, warn};
use wupdedup::storage::local::FileInfo;
use wupdedup::{config, db, dedupe, logging, profiler, storage};

#[derive(Parser, Debug)]
#[command(name = "wupdedup")]
#[command(author = "Tim Blaktu")]
#[command(version = "0.1.0")]
#[command(about = "A modular multicloud storage management and deduplication tool", long_about = None)]
struct Cli {
    /// Log level: trace, debug, info, warn, error [default: info; config
    /// key log_level, env WUPDEDUP_LOG_LEVEL]
    #[arg(short, long)]
    log_level: Option<String>,

    /// Index (SQLite) file [default: wupdedup.db; config key db_file, env
    /// WUPDEDUP_DB_FILE]
    #[arg(short, long)]
    db_file: Option<String>,

    /// Log the total run time [config key profile.enabled, env
    /// WUPDEDUP_PROFILE__ENABLED]
    #[arg(long)]
    profile: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Scan storage locations for files
    Scan {
        /// Scan local filesystem
        #[arg(long)]
        local: Option<String>,

        /// Scan SmugMug (requires API credentials)
        #[arg(long)]
        smugmug: bool,
    },

    /// Find and optionally remove duplicate files
    Dedupe {
        /// Show duplicates only (no action taken)
        #[arg(long)]
        show_only: bool,

        /// Deduplication strategy: delete, move, symlink, or archive
        #[arg(long, value_enum)]
        strategy: Option<Strategy>,

        /// Target directory for move/archive strategies
        #[arg(long)]
        target_dir: Option<String>,

        /// Apply the strategy. Without this flag dedupe only reports what it
        /// would do; nothing on disk is changed.
        #[arg(long)]
        yes: bool,

        /// Perform a dry run (preview changes without applying)
        #[arg(long)]
        dry_run: bool,
    },

    /// Show statistics about stored files
    Stats,
}

#[derive(Debug, Clone, ValueEnum)]
enum Strategy {
    /// Delete duplicate files (keep the first occurrence)
    Delete,
    /// Move duplicates to a target directory
    Move,
    /// Replace duplicates with symlinks (Unix only)
    Symlink,
    /// Archive duplicates preserving directory structure
    Archive,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Precedence: CLI > environment (incl. .env) > config files > defaults.
    // CLI options override only when given.
    let mut config = config::Config::load()?;
    if let Some(log_level) = cli.log_level {
        config.log_level = log_level;
    }
    if let Some(db_file) = cli.db_file {
        config.db_file = db_file;
    }
    if cli.profile {
        config.profile.enabled = true;
    }

    logging::init(&config.log_level)?;
    debug!("Starting wupdedup");

    // Handle CLI commands
    if let Some(command) = cli.command {
        match command {
            Commands::Scan { local, smugmug } => {
                // Override config with command-specific options
                if let Some(path) = local {
                    config.local = Some(config::LocalConfig {
                        root_path: path.into(),
                    });
                }

                if smugmug && config.smugmug.is_none() {
                    error!("SmugMug credentials not configured");
                    return Ok(());
                }

                run_scan(&config).await?;
            }
            Commands::Dedupe {
                show_only,
                strategy,
                target_dir,
                yes,
                dry_run,
            } => {
                run_dedupe(&config, show_only, strategy, target_dir, yes, dry_run).await?;
            }
            Commands::Stats => {
                show_stats(&config).await?;
            }
        }
    } else {
        // Default behavior: scan the configured sources
        run_scan(&config).await?;
    }

    debug!("wupdedup exiting");
    Ok(())
}

async fn run_scan(config: &config::Config) -> Result<()> {
    info!("Starting scan operation");

    // Initialize profiler if enabled
    let mut profiler = profiler::Profiler::new(config.profile.clone());
    profiler.start()?;

    let sources = storage::load_sources(config)?;
    let db = db::DB::init(&config.db_file)?;

    // Each source only lists; the scan loop writes its entries to the index.
    for source in &sources {
        let report = storage::scan_source(source.as_ref(), &db).await?;
        info!(
            "Scan complete for {}: {} files indexed, {} stale entries removed",
            source.name(),
            report.entries,
            report.pruned
        );
    }

    // Stop profiler
    profiler.stop()?;

    // Close database
    db.close()?;

    info!("All scans complete");
    Ok(())
}

async fn run_dedupe(
    config: &config::Config,
    show_only: bool,
    strategy: Option<Strategy>,
    target_dir: Option<String>,
    yes: bool,
    dry_run: bool,
) -> Result<()> {
    info!("Starting deduplication analysis");

    // The index is only read here: open it read-only so a typo in
    // --db-file never creates an empty index.
    let db = db::DB::open(&config.db_file, db::Mode::ReadOnly)?;
    let bucket_names = db.source_names()?;

    let mut total_duplicate_groups = 0;
    let mut total_duplicate_files = 0;
    let mut total_space_wasted: u64 = 0;
    let mut any_duplicates_found = false;

    println!("\n=== Duplicate Files Report ===");

    for bucket_name in &bucket_names {
        let bucket = db.bucket(bucket_name)?;
        // Grouped in SQL (GROUP BY digest, size HAVING count(*) > 1),
        // within this bucket only.
        let duplicates = bucket.duplicate_groups()?;

        if duplicates.is_empty() {
            continue;
        }

        any_duplicates_found = true;
        println!("\n--- Storage: {} ---", bucket_name);

        for group in &duplicates {
            total_duplicate_groups += 1;
            total_duplicate_files += group.files.len() - 1; // Count extras only
            // All but the first copy are wasted space
            total_space_wasted += group.size * (group.files.len() as u64 - 1);

            let hash = &group.hash;
            println!("\nHash: {}", &hash[..16.min(hash.len())]); // Show first 16 chars of hash
            println!("Files ({}):", group.files.len());

            for file in &group.files {
                println!("  {}", file.key());
            }
        }
    }

    if !any_duplicates_found {
        println!("\nNo duplicate files found.");
    }

    // Copies of one file in different sources, matched by size + MD5 (the
    // digest cloud providers list). Report only: never acted on.
    let cross = db.cross_source_groups()?;
    if !cross.is_empty() {
        println!("\n=== Same file in several sources (size + MD5, report only) ===");
        for group in &cross {
            println!("\nMD5: {} ({} bytes)", group.md5, group.size);
            for file in &group.files {
                println!("  [{}] {}", file.source, file.row.key());
            }
        }
    }

    println!("\n=== Summary ===");
    println!("Total duplicate groups: {}", total_duplicate_groups);
    println!("Total duplicate files:  {}", total_duplicate_files);
    println!(
        "Space wasted:          {} MB",
        total_space_wasted / (1024 * 1024)
    );

    // Apply deduplication if requested
    if !show_only && total_duplicate_groups > 0 {
        if let Some(strat) = strategy {
            // Convert CLI strategy to dedupe module strategy
            let dedupe_strategy = match strat {
                Strategy::Delete => dedupe::DedupeStrategy::Delete,
                Strategy::Move => {
                    let dir = target_dir.as_ref().ok_or_else(|| {
                        anyhow::anyhow!("--target-dir required for move strategy")
                    })?;
                    dedupe::DedupeStrategy::Move(PathBuf::from(dir))
                }
                Strategy::Symlink => dedupe::DedupeStrategy::Symlink,
                Strategy::Archive => {
                    let dir = target_dir.as_ref().ok_or_else(|| {
                        anyhow::anyhow!("--target-dir required for archive strategy")
                    })?;
                    dedupe::DedupeStrategy::Archive(PathBuf::from(dir))
                }
            };

            // Report-only unless the user explicitly opted in with --yes.
            let report_only = !yes && !dry_run;
            let engine = dedupe::DedupeEngine::new(dedupe_strategy, dry_run || report_only);

            println!("\n=== Applying Deduplication ===");
            if dry_run {
                println!("[DRY RUN MODE - No files will be modified]");
            } else if report_only {
                println!("[REPORT ONLY - No files will be modified; pass --yes to apply]");
            }

            let mut total_result = dedupe::DedupeResult::default();

            // Process duplicates from each bucket
            for bucket_name in &bucket_names {
                let bucket = db.bucket(bucket_name)?;
                // Only local trees are acted on: other sources' keys are not
                // local paths, even when they carry a BLAKE3 digest.
                let kind = bucket.kind()?;
                if kind.as_deref() != Some("local") {
                    debug!(
                        "Not acting on source '{}' (kind {:?}): not a local tree",
                        bucket_name, kind
                    );
                    continue;
                }

                for group in bucket.duplicate_groups()? {
                    let hash = &group.hash;
                    // Rebuild the scan records; the engine re-checks each one
                    // against the disk before acting. Rows that are not local
                    // files (no BLAKE3 digest or mtime, e.g. SmugMug) are
                    // skipped.
                    let mut records: Vec<FileInfo> = Vec::new();

                    for row in &group.files {
                        match FileInfo::from_row(row) {
                            Ok(file_info) => {
                                // lstat: a dangling symlink still counts as present
                                if std::fs::symlink_metadata(&file_info.path).is_ok() {
                                    records.push(file_info);
                                } else {
                                    warn!("File no longer exists: {:?}", file_info.path);
                                }
                            }
                            Err(e) => {
                                warn!("Not a local file record '{}': {:#}", row.key(), e);
                            }
                        }
                    }

                    // Only process if we have at least 2 existing files
                    if records.len() >= 2 {
                        // Sort by path for a deterministic kept file
                        records.sort_by(|a, b| a.path.cmp(&b.path));
                        debug!(
                            "Processing {} duplicates with hash: {}",
                            records.len(),
                            hash
                        );
                        match engine.process_duplicates(&records) {
                            Ok(result) => total_result.merge(result),
                            Err(e) => {
                                error!("Failed to process duplicate group {}: {:#}", hash, e);
                                total_result.failed += records.len() - 1;
                            }
                        }
                    } else if records.len() == 1 {
                        debug!("Only one file remains for hash {}, skipping", hash);
                    }
                }
            }

            if !total_result.refused.is_empty() {
                println!("\n=== Refused by safety check ===");
                for reason in &total_result.refused {
                    println!("  {}", reason);
                }
            }

            println!("\n=== Deduplication Complete ===");
            println!("{}", total_result.summary());

            if total_result.failed > 0 {
                db.close()?;
                anyhow::bail!("{} dedupe action(s) failed", total_result.failed);
            }
        } else {
            println!("\nNote: Use --strategy to choose an action for duplicates.");
            println!("Available strategies: delete, move, symlink, archive");
            println!("Without --yes, a strategy only reports what it would do.");
        }
    }

    db.close()?;

    Ok(())
}

async fn show_stats(config: &config::Config) -> Result<()> {
    info!("Gathering statistics");

    let db = db::DB::open(&config.db_file, db::Mode::ReadOnly)?;
    let bucket_names = db.source_names()?;

    for bucket_name in &bucket_names {
        let bucket = db.bucket(bucket_name)?;
        let count = bucket.count()?;
        if count > 0 {
            info!("{} storage: {} files indexed", bucket_name, count);
        }
    }

    db.close()?;

    Ok(())
}
