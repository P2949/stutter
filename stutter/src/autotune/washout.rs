use std::time::Duration;

pub(crate) const DEFAULT_WASHOUT_SECONDS: u64 = 10;
pub(crate) const DEFAULT_WASHOUT_VERIFY_INTERVAL_MS: u64 = 1_000;
pub(crate) const MIN_WASHOUT_SECONDS: u64 = 1;
pub(crate) const MAX_WASHOUT_SECONDS: u64 = 60;
pub(crate) const MIN_WASHOUT_VERIFY_INTERVAL_MS: u64 = 100;
pub(crate) const MAX_WASHOUT_VERIFY_INTERVAL_MS: u64 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WashoutWindowConfig {
    pub washout_seconds: u64,
    pub verify_interval_ms: u64,
}

impl Default for WashoutWindowConfig {
    fn default() -> Self {
        Self {
            washout_seconds: DEFAULT_WASHOUT_SECONDS,
            verify_interval_ms: DEFAULT_WASHOUT_VERIFY_INTERVAL_MS,
        }
    }
}

impl WashoutWindowConfig {
    pub fn washout_duration(&self) -> Duration {
        Duration::from_secs(self.washout_seconds)
    }

    pub fn verify_interval(&self) -> Duration {
        Duration::from_millis(self.verify_interval_ms)
    }

    pub fn with_washout(mut self, seconds: u64, verify_interval_ms: u64) -> Self {
        self.washout_seconds = seconds.clamp(MIN_WASHOUT_SECONDS, MAX_WASHOUT_SECONDS);
        self.verify_interval_ms = verify_interval_ms.clamp(
            MIN_WASHOUT_VERIFY_INTERVAL_MS,
            MAX_WASHOUT_VERIFY_INTERVAL_MS,
        );
        self
    }

    pub fn washout_ms(&self) -> u64 {
        self.washout_seconds.saturating_mul(1_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_use_ten_second_washout() {
        let config = WashoutWindowConfig::default();

        assert_eq!(DEFAULT_WASHOUT_SECONDS, 10);
        assert_eq!(config.washout_seconds, DEFAULT_WASHOUT_SECONDS);
        assert_eq!(config.washout_ms(), 10_000);
        assert_eq!(config.verify_interval_ms, 1_000);
    }

    #[test]
    fn washout_seconds_can_be_overridden_internally() {
        let config =
            WashoutWindowConfig::default().with_washout(25, DEFAULT_WASHOUT_VERIFY_INTERVAL_MS);

        assert_eq!(config.washout_seconds, 25);
        assert_eq!(config.washout_duration(), Duration::from_secs(25));
        assert_eq!(config.washout_ms(), 25_000);
        assert_eq!(config.verify_interval_ms, 1_000);
    }

    #[test]
    fn washout_config_can_override_seconds_and_verify_interval() {
        let config = WashoutWindowConfig::default().with_washout(30, 2_000);

        assert_eq!(config.washout_seconds, 30);
        assert_eq!(config.verify_interval_ms, 2_000);
        assert_eq!(config.washout_duration(), Duration::from_secs(30));
        assert_eq!(config.verify_interval(), Duration::from_millis(2_000));
    }

    #[test]
    fn washout_config_clamps_out_of_range_values() {
        let low = WashoutWindowConfig::default().with_washout(0, 50);
        assert_eq!(low.washout_seconds, MIN_WASHOUT_SECONDS);
        assert_eq!(low.verify_interval_ms, MIN_WASHOUT_VERIFY_INTERVAL_MS);

        let high = WashoutWindowConfig::default().with_washout(600, 50_000);
        assert_eq!(high.washout_seconds, MAX_WASHOUT_SECONDS);
        assert_eq!(high.verify_interval_ms, MAX_WASHOUT_VERIFY_INTERVAL_MS);
    }
}
