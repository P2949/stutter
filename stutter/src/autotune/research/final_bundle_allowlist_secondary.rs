//! The typed shape of a study's secondary figures per build (`secondary_metrics`).

use serde_json::Value;

use super::{is_or_null, object_fields};

pub(in crate::autotune::research) fn secondary(value: &Value) -> bool {
    let Some(builds) = value.as_object() else {
        return false;
    };
    const KEYS: &[&str] = &[
        "attempts_sealed",
        "attempts_failed",
        "mean_fps",
        "one_percent_low_fps",
        "game_p99_frame_ms",
        "stutter_p99_frame_ms",
        "observed_windows",
        "thermal_degraded_windows",
        "cpu_power_limited_windows",
        "gpu_power_limited_windows",
        "peak_cpu_millidegrees",
        "peak_gpu_millidegrees",
        "fps_variation_percent",
        "outside_cpu_percent",
        "gpu_watts",
        "foreground_p99_ms",
    ];
    builds.values().all(|row| {
        object_fields(row, KEYS, &[])
            && ["attempts_sealed", "attempts_failed", "observed_windows"]
                .iter()
                .all(|key| row[*key].is_u64())
            && [
                "mean_fps",
                "one_percent_low_fps",
                "game_p99_frame_ms",
                "stutter_p99_frame_ms",
                "fps_variation_percent",
                "outside_cpu_percent",
                "gpu_watts",
                "foreground_p99_ms",
            ]
            .iter()
            .all(|key| is_or_null(&row[*key], Value::is_number))
            && [
                "thermal_degraded_windows",
                "cpu_power_limited_windows",
                "gpu_power_limited_windows",
                "peak_cpu_millidegrees",
                "peak_gpu_millidegrees",
            ]
            .iter()
            .all(|key| is_or_null(&row[*key], Value::is_u64))
    })
}
