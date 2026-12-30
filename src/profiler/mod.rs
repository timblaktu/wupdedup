use anyhow::Result;
use std::time::Instant;
use tracing::{debug, info};

use crate::config::ProfileConfig;

/// Wall-clock timing of a run, enabled with `--profile`. Logs the total
/// duration at `info` level when stopped.
pub struct Profiler {
    config: ProfileConfig,
    start_time: Option<Instant>,
}

impl Profiler {
    pub fn new(config: ProfileConfig) -> Self {
        Self {
            config,
            start_time: None,
        }
    }

    pub fn start(&mut self) -> Result<()> {
        if !self.config.enabled {
            return Ok(());
        }

        debug!("Starting profiler");
        self.start_time = Some(Instant::now());
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        if !self.config.enabled {
            return Ok(());
        }

        if let Some(start) = self.start_time {
            info!("Profiling complete. Total duration: {:?}", start.elapsed());
        }

        debug!("Profiler stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn test_profiler_disabled() {
        let mut profiler = Profiler::new(ProfileConfig { enabled: false });
        profiler.start().unwrap();
        assert!(profiler.start_time.is_none());
        profiler.stop().unwrap();
    }

    #[test]
    fn test_profiler_elapsed_time() {
        let mut profiler = Profiler::new(ProfileConfig { enabled: true });
        profiler.start().unwrap();

        thread::sleep(Duration::from_millis(20));

        let elapsed = profiler.start_time.unwrap().elapsed();
        assert!(elapsed >= Duration::from_millis(20));

        profiler.stop().unwrap();
    }
}
