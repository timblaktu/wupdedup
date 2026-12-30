use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::Write;
use std::path::{Path, PathBuf};
use tracing::{debug, info};
use wupdedup::journal::Journal;
use wupdedup::plan::apply::{Applier, Remotes};
use wupdedup::storage::local::LocalFs;
use wupdedup::{config, db, dedupe, logging, plan, profiler, storage};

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

    /// Action journal (SQLite) written by apply [default:
    /// <db_file>.journal.db; config key journal_file, env
    /// WUPDEDUP_JOURNAL_FILE]
    #[arg(long)]
    journal_file: Option<String>,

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

        /// Remove index entries a complete listing no longer contains, even
        /// many of them. Without it, an rclone source keeps its entries when
        /// more than 10% (and at least 100) would go: a cloud listing can
        /// come back short without an error. Use it after `apply` deleted
        /// files, or after adding an `exclude`.
        #[arg(long)]
        accept_removals: bool,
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

    /// Write a reviewable plan (JSON) of the actions for every duplicate
    Plan {
        /// What to do with duplicates: delete, move, symlink, or archive
        #[arg(long, value_enum, default_value = "delete")]
        strategy: Strategy,

        /// Target directory for move/archive strategies
        #[arg(long)]
        target_dir: Option<String>,

        /// Write the plan to this file [default: stdout]
        #[arg(long)]
        out: Option<PathBuf>,
    },

    /// Re-verify and execute the actions of a plan file
    Apply {
        /// The plan file written by `wupdedup plan`
        plan: PathBuf,

        /// Execute the actions. Without this flag apply only reports what it
        /// would do (after the safety check); nothing is changed.
        #[arg(long)]
        yes: bool,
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
    if let Some(journal_file) = cli.journal_file {
        config.journal_file = Some(journal_file);
    }
    if cli.profile {
        config.profile.enabled = true;
    }

    // A plan written to stdout must not be mixed with log lines.
    let plan_on_stdout = matches!(&cli.command, Some(Commands::Plan { out: None, .. }));
    logging::init_to(&config.log_level, plan_on_stdout)?;
    debug!("Starting wupdedup");

    // Handle CLI commands
    if let Some(command) = cli.command {
        match command {
            Commands::Scan {
                local,
                accept_removals,
            } => {
                // Override config with command-specific options
                if let Some(path) = local {
                    config.local = Some(config::LocalConfig {
                        root_path: path.into(),
                    });
                }

                run_scan(&config, storage::ScanOptions { accept_removals }).await?;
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
            Commands::Plan {
                strategy,
                target_dir,
                out,
            } => {
                run_plan(&config, strategy, target_dir, out)?;
            }
            Commands::Apply { plan, yes } => {
                run_apply(&config, &plan, yes)?;
            }
            Commands::Stats => {
                show_stats(&config).await?;
            }
        }
    } else {
        // Default behavior: scan the configured sources
        run_scan(&config, storage::ScanOptions::default()).await?;
    }

    debug!("wupdedup exiting");
    Ok(())
}

async fn run_scan(config: &config::Config, options: storage::ScanOptions) -> Result<()> {
    info!("Starting scan operation");

    // Initialize profiler if enabled
    let mut profiler = profiler::Profiler::new(config.profile.clone());
    profiler.start()?;

    let sources = storage::load_sources(config)?;
    let db = db::DB::init(&config.db_file)?;

    // Each source only lists; the scan loop writes its entries to the index.
    for source in &sources {
        let report = storage::scan_source_with(source.as_ref(), &db, options).await?;
        info!(
            "Scan complete for {}: {} files indexed, {} stale entries removed, \
             {} image hashes computed, {} reused",
            source.name(),
            report.entries,
            report.pruned,
            report.images.computed,
            report.images.reused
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
    // digest cloud providers list). Report only: never acted on, also when
    // one copy is inside an archive.
    let cross = db.cross_source_groups()?;
    if !cross.is_empty() {
        println!("\n=== Same file in several sources (size + MD5, report only) ===");
        for group in &cross {
            println!("\nMD5: {} ({} bytes)", group.md5, group.size);
            for file in &group.files {
                // Archive copies and exports say where they came from.
                let origin = match file.row.provenance.as_deref() {
                    None | Some("live") => String::new(),
                    Some(p) => format!(" ({p})"),
                };
                println!("  [{}] {}{origin}", file.source, file.row.key());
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

    // Apply deduplication if requested: plan + apply, as `wupdedup plan`
    // and `wupdedup apply` would.
    if !show_only && total_duplicate_groups > 0 {
        if let Some(strat) = strategy {
            let dedupe_strategy = to_dedupe_strategy(strat, target_dir.as_deref())?;
            let plan = plan::build_plan_with(&db, &dedupe_strategy, &(&config.similarity).into())?;
            db.close()?;
            let bytes = plan.to_bytes()?;
            let plan_id = plan::plan_id(&bytes);

            // Report-only unless the user explicitly opted in with --yes.
            let execute = yes && !dry_run;
            println!("\n=== Applying Deduplication ===");
            if dry_run {
                println!("[DRY RUN MODE - No files will be modified]");
            } else if !execute {
                println!("[REPORT ONLY - No files will be modified; pass --yes to apply]");
            }

            let result = apply_plan(config, &plan, &plan_id, None, execute)?;
            print_outcome(&result, "Deduplication Complete");
            if result.failed > 0 {
                anyhow::bail!("{} dedupe action(s) failed", result.failed);
            }
            return Ok(());
        } else {
            println!("\nNote: Use --strategy to choose an action for duplicates.");
            println!("Available strategies: delete, move, symlink, archive");
            println!("Without --yes, a strategy only reports what it would do.");
        }
    }

    db.close()?;

    Ok(())
}

fn to_dedupe_strategy(
    strategy: Strategy,
    target_dir: Option<&str>,
) -> Result<dedupe::DedupeStrategy> {
    Ok(match strategy {
        Strategy::Delete => dedupe::DedupeStrategy::Delete,
        Strategy::Move => dedupe::DedupeStrategy::Move(PathBuf::from(
            target_dir.ok_or_else(|| anyhow::anyhow!("--target-dir required for move strategy"))?,
        )),
        Strategy::Symlink => dedupe::DedupeStrategy::Symlink,
        Strategy::Archive => dedupe::DedupeStrategy::Archive(PathBuf::from(
            target_dir
                .ok_or_else(|| anyhow::anyhow!("--target-dir required for archive strategy"))?,
        )),
    })
}

/// Apply `plan` (id `plan_id`, read from `file`): journal opened for
/// writing when executing, read-only (to show done actions) otherwise.
fn apply_plan(
    config: &config::Config,
    plan: &plan::Plan,
    plan_id: &str,
    file: Option<&str>,
    execute: bool,
) -> Result<dedupe::DedupeResult> {
    let journal_path = config.journal_path();
    let journal = if execute {
        Some(Journal::open(&journal_path)?)
    } else {
        Journal::open_read_only(&journal_path)?
    };
    let mut applier = Applier::new(execute, journal, &LocalFs, Remotes::new(&config.rclone));
    let result = applier.apply(plan, plan_id, file)?;
    if execute {
        info!("Journal: {}", journal_path.display());
    }
    Ok(result)
}

fn print_outcome(result: &dedupe::DedupeResult, title: &str) {
    if !result.refused.is_empty() {
        println!("\n=== Refused by safety check ===");
        for reason in &result.refused {
            println!("  {}", reason);
        }
    }
    if !result.failures.is_empty() {
        println!("\n=== Failed ===");
        for failure in &result.failures {
            println!("  {}", failure);
        }
    }
    println!("\n=== {title} ===");
    println!("{}", result.summary());
}

fn run_plan(
    config: &config::Config,
    strategy: Strategy,
    target_dir: Option<String>,
    out: Option<PathBuf>,
) -> Result<()> {
    let strategy = to_dedupe_strategy(strategy, target_dir.as_deref())?;
    // Read-only: a typo in --db-file never creates an empty index.
    let db = db::DB::open(&config.db_file, db::Mode::ReadOnly)?;
    let plan = plan::build_plan_with(&db, &strategy, &(&config.similarity).into())?;
    db.close()?;
    let bytes = plan.to_bytes()?;
    let summary = format!(
        "Plan {}: {} groups, {} actions (strategy {}), {} for review",
        &plan::plan_id(&bytes)[..16],
        plan.groups.len(),
        plan.action_count(),
        plan.strategy,
        plan.review.len()
    );
    match out {
        Some(path) => {
            std::fs::write(&path, &bytes)
                .with_context(|| format!("Failed to write plan {}", path.display()))?;
            println!("{summary}");
            println!("Written to {}", path.display());
            println!(
                "Review or edit it, then: wupdedup apply {} (add --yes to execute)",
                path.display()
            );
        }
        None => {
            std::io::stdout().write_all(&bytes)?;
            eprintln!("{summary}");
        }
    }
    Ok(())
}

fn run_apply(config: &config::Config, path: &Path, yes: bool) -> Result<()> {
    let bytes =
        std::fs::read(path).with_context(|| format!("Failed to read plan {}", path.display()))?;
    let plan_id = plan::plan_id(&bytes);
    let plan =
        plan::Plan::parse(&bytes).with_context(|| format!("Cannot apply {}", path.display()))?;

    println!(
        "\n=== Applying plan {} (id {}, {} actions) ===",
        path.display(),
        &plan_id[..16],
        plan.action_count()
    );
    if !yes {
        println!("[REPORT ONLY - No files will be modified; pass --yes to apply]");
    }
    let shown = path.display().to_string();
    let result = apply_plan(config, &plan, &plan_id, Some(&shown), yes)?;
    print_outcome(&result, "Apply Complete");
    if yes {
        println!("Journal: {}", config.journal_path().display());
    }
    if result.failed > 0 {
        anyhow::bail!("{} action(s) failed", result.failed);
    }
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
