use anyhow::Result;
use tracing::{Level, debug};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

/// Map a log level name (case-insensitive) to a tracing level; unknown
/// names fall back to `info`.
pub fn parse_level(log_level: &str) -> Level {
    match log_level.to_lowercase().as_str() {
        "trace" => Level::TRACE,
        "debug" => Level::DEBUG,
        "info" => Level::INFO,
        "warn" | "warning" => Level::WARN,
        "error" => Level::ERROR,
        _ => Level::INFO,
    }
}

/// Install the global tracing subscriber. `RUST_LOG`, when set, overrides
/// `log_level`.
pub fn init(log_level: &str) -> Result<()> {
    let level = parse_level(log_level);
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level.to_string()));

    tracing_subscriber::registry()
        .with(
            fmt::layer()
                .with_target(true)
                .with_thread_ids(true)
                .with_thread_names(true)
                .with_file(true)
                .with_line_number(true),
        )
        .with(env_filter)
        .init();

    debug!("Logging initialized with level: {}", log_level);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_level() {
        let cases = [
            ("trace", Level::TRACE),
            ("debug", Level::DEBUG),
            ("info", Level::INFO),
            ("warn", Level::WARN),
            ("warning", Level::WARN),
            ("error", Level::ERROR),
            ("invalid", Level::INFO),
            ("INFO", Level::INFO),
            ("Debug", Level::DEBUG),
        ];

        for (input, expected) in cases {
            assert_eq!(parse_level(input), expected, "input: {}", input);
        }
    }
}
