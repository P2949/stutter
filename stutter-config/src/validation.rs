use crate::{TARGET_PIDS_MAX, config_model::MonitorConfig, error::ConfigError};

/// Polling faster than this is a busy loop.
const MIN_POLL_MS: u64 = 50;
/// No reporting or clustering window is longer than an hour.
const MAX_PERIOD_MS: u64 = 3_600_000;

fn require_at_least(field: &'static str, value: u64, min: u64) -> Result<(), ConfigError> {
    if value < min {
        invalid(field, value, "is below the lowest accepted value")
    } else {
        Ok(())
    }
}

pub fn validate_static_config(config: &MonitorConfig) -> Result<(), ConfigError> {
    require_nonzero("timing.summary_period_ms", config.timing.summary_period_ms)?;
    require_nonzero(
        "timing.spike_threshold_ns",
        config.timing.spike_threshold_ns,
    )?;

    if matches!(config.timing.epoch_period_ms, Some(0)) {
        return invalid(
            "timing.epoch_period_ms",
            0,
            "must be greater than zero when set",
        );
    }

    require_nonzero(
        "diagnosis.live_cluster_window_ms",
        config.diagnosis.live_cluster_window_ms,
    )?;
    validate_target_max_tasks(config.target.max_tasks)?;

    for (field, value) in [
        ("focus.foreground_poll_ms", config.focus.foreground_poll_ms),
        ("focus.auto_focus_poll_ms", config.focus.auto_focus_poll_ms),
        ("watch.poll_ms", config.watch.poll_ms),
    ] {
        require_at_least(field, value, MIN_POLL_MS)?;
    }
    require_nonzero(
        "focus.foreground_max_stale_ms",
        config.focus.foreground_max_stale_ms,
    )?;
    require_nonzero(
        "focus.auto_focus_required_polls",
        u64::from(config.focus.auto_focus_required_polls),
    )?;
    // A NaN threshold compares false with everything and would silently never select.
    if !(0.0..=1.0).contains(&config.focus.auto_focus_min_confidence) {
        return invalid(
            "focus.auto_focus_min_confidence",
            0,
            "must be a number from 0 to 1",
        );
    }
    let margin = config.focus.auto_focus_switch_margin;
    if !(margin.is_finite() && margin >= 0.0) {
        return invalid(
            "focus.auto_focus_switch_margin",
            0,
            "must be a finite number, zero or more",
        );
    }
    require_at_most(
        "timing.summary_period_ms",
        config.timing.summary_period_ms,
        MAX_PERIOD_MS,
    )?;
    require_at_most(
        "timing.spike_threshold_ns",
        config.timing.spike_threshold_ns,
        MAX_PERIOD_MS * 1_000_000,
    )?;
    require_at_most(
        "diagnosis.live_cluster_window_ms",
        config.diagnosis.live_cluster_window_ms,
        MAX_PERIOD_MS,
    )?;

    if let Some(threshold_ns) = config.alerts.threshold_ns {
        require_nonzero("alerts.threshold_ns", threshold_ns)?;
    }

    require_nonzero(
        "alerts.desktop_timeout_ms",
        config.alerts.desktop_timeout_ms,
    )?;
    require_at_most(
        "alerts.desktop_timeout_ms",
        config.alerts.desktop_timeout_ms,
        120_000,
    )?;

    require_nonzero(
        "mangohud.tail_idle_sleep_ms",
        config.mangohud.tail_idle_sleep_ms,
    )?;
    require_at_most(
        "mangohud.tail_idle_sleep_ms",
        config.mangohud.tail_idle_sleep_ms,
        5_000,
    )?;
    require_nonzero(
        "mangohud.alignment_poll_ms",
        config.mangohud.alignment_poll_ms,
    )?;
    require_at_most(
        "mangohud.alignment_poll_ms",
        config.mangohud.alignment_poll_ms,
        10_000,
    )?;

    if config.outputs.otel_service_name.trim().is_empty() {
        return invalid(
            "outputs.otel_service_name",
            &config.outputs.otel_service_name,
            "must not be empty",
        );
    }

    if matches!(
        config.outputs.otlp_endpoint.as_deref().map(str::trim),
        Some("")
    ) {
        return invalid("outputs.otlp_endpoint", "", "must not be empty when set");
    }

    Ok(())
}

pub fn validate_target_max_tasks(max_tasks: usize) -> Result<(), ConfigError> {
    if max_tasks == 0 {
        return invalid("target.max_tasks", max_tasks, "must be greater than zero");
    }

    if max_tasks > TARGET_PIDS_MAX {
        return invalid(
            "target.max_tasks",
            max_tasks,
            "must not exceed TARGET_PIDS_MAX",
        );
    }

    Ok(())
}

fn require_nonzero(field: &'static str, value: u64) -> Result<(), ConfigError> {
    if value == 0 {
        invalid(field, value, "must be greater than zero")
    } else {
        Ok(())
    }
}

fn require_at_most(field: &'static str, value: u64, max: u64) -> Result<(), ConfigError> {
    if value > max {
        invalid(field, value, format!("must be <= {max}"))
    } else {
        Ok(())
    }
}

fn invalid<T>(
    field: &'static str,
    value: impl ToString,
    reason: impl Into<String>,
) -> Result<T, ConfigError> {
    Err(ConfigError::invalid_value(
        field,
        value.to_string(),
        reason.into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::{validate_static_config, validate_target_max_tasks};
    use crate::{TARGET_PIDS_MAX, config_model::MonitorConfig, error::ConfigError};

    #[test]
    fn focus_thresholds_must_be_numbers_and_polls_not_busy_loops() {
        for edit in [
            (|c: &mut MonitorConfig| c.focus.auto_focus_min_confidence = f32::NAN)
                as fn(&mut MonitorConfig),
            |c| c.focus.auto_focus_min_confidence = 1.5,
            |c| c.focus.auto_focus_switch_margin = f32::INFINITY,
            |c| c.focus.auto_focus_required_polls = 0,
            |c| c.focus.foreground_poll_ms = 1,
            |c| c.watch.poll_ms = 1,
            |c| c.timing.summary_period_ms = u64::MAX,
        ] {
            let mut config = MonitorConfig::default();
            assert!(validate_static_config(&config).is_ok());
            edit(&mut config);
            assert!(validate_static_config(&config).is_err());
        }
    }

    fn valid_static_config() -> MonitorConfig {
        MonitorConfig::default()
    }

    fn invalid_field(error: ConfigError) -> String {
        match error {
            ConfigError::InvalidValue { field, .. } => field,
            other => panic!("expected invalid value error, got {other:?}"),
        }
    }

    #[test]
    fn static_config_accepts_default_like_values() {
        assert!(validate_static_config(&valid_static_config()).is_ok());
    }

    #[test]
    fn target_max_tasks_rejects_zero_and_shared_limit_overflow() {
        assert_eq!(
            invalid_field(validate_target_max_tasks(0).unwrap_err()),
            "target.max_tasks"
        );
        assert_eq!(
            invalid_field(validate_target_max_tasks(TARGET_PIDS_MAX + 1).unwrap_err()),
            "target.max_tasks"
        );
    }

    #[test]
    fn static_config_rejects_pure_scalar_invalid_values() {
        let mut config = valid_static_config();
        config.timing.summary_period_ms = 0;
        assert_eq!(
            invalid_field(validate_static_config(&config).unwrap_err()),
            "timing.summary_period_ms"
        );

        let mut config = valid_static_config();
        config.outputs.otel_service_name = " ".to_owned();
        assert_eq!(
            invalid_field(validate_static_config(&config).unwrap_err()),
            "outputs.otel_service_name"
        );

        let mut config = valid_static_config();
        config.mangohud.alignment_poll_ms = 10_001;
        assert_eq!(
            invalid_field(validate_static_config(&config).unwrap_err()),
            "mangohud.alignment_poll_ms"
        );
    }
}
