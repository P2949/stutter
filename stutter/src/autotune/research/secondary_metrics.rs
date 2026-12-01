//! The secondary figures of a study, per build (PLAN P5): beside the primary metric a verdict is judged on, what the
//! sealed records show of mean and 1%-low FPS, the frame tail the game reported and the one Stutter measured, failed
//! attempts, and thermal and power state. Descriptive only: nothing here changes a verdict. A figure with no
//! population is absent, never zero.

use std::{
    collections::BTreeMap,
    fs::File,
    os::fd::{AsFd, OwnedFd},
};

use serde_json::{Map, Value, json};

use super::super::{
    AttemptOutcome, AttemptRecord, ResearchIntentV1, ResearchJournal,
    driver::build_schedule,
    report::AttemptEvidenceV1,
    report_store::{read_evidence, read_private},
    resident_observer::{WINDOWS_FILE, archive},
};

#[derive(Default)]
struct Build {
    sealed: u64,
    failed: u64,
    fps: Vec<f64>,
    one_percent_low: Vec<f64>,
    p99_ms: Vec<f64>,
    stutter_p99_ms: Vec<f64>,
    observed_windows: u64,
    thermal_degraded: u64,
    cpu_power_limited: u64,
    gpu_power_limited: u64,
    peak_cpu_mc: Option<i32>,
    peak_gpu_mc: Option<i32>,
}

fn mean(values: &[f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    json!({ "mean": values.iter().sum::<f64>() / values.len() as f64, "runs": values.len() })
}

fn summarize(
    records: &[AttemptRecord],
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    windows: &[Value],
) -> Option<Value> {
    let mut builds: BTreeMap<String, Build> = BTreeMap::new();
    for record in records {
        let name = serde_json::to_value(record.slot.arm)
            .ok()?
            .as_str()?
            .to_owned();
        let build = builds.entry(name).or_default();
        build.sealed += 1;
        if !matches!(record.outcome, AttemptOutcome::Completed { .. }) {
            build.failed += 1;
        }
        let index = record.slot.index;
        if let Some(item) = evidence.get(&index) {
            // A long session has no native result: its FPS field is a placeholder and is not read.
            if let Some(native) = &item.native_completion {
                build.fps.push(item.average_fps);
                if let Some(stats) = native.context.as_ref().and_then(|c| c.frame_stats) {
                    build.one_percent_low.push(stats.one_percent_low_fps);
                    build.p99_ms.push(stats.p99_frame_ms);
                }
            }
            if let Some(thermal) = item.thermal {
                build.peak_cpu_mc = build.peak_cpu_mc.max(thermal.end.cpu_mc);
                build.peak_gpu_mc = build.peak_gpu_mc.max(thermal.end.gpu_mc);
            }
        }
        for window in windows
            .iter()
            .filter(|window| window["attempt"].as_u64() == Some(u64::from(index)))
        {
            let guards = &window["guards"];
            if guards.is_null() {
                continue;
            }
            build.observed_windows += 1;
            if let Some(tail) = guards["frame_p99_ms"].as_f64()
                && guards["frame_samples"].as_u64().is_some_and(|n| n > 0)
            {
                build.stutter_p99_ms.push(tail);
            }
            build.thermal_degraded += u64::from(guards["thermal_degraded"] == true);
            build.cpu_power_limited += u64::from(guards["cpu_power_limited"] == true);
            build.gpu_power_limited += u64::from(guards["gpu_power_limited"] == true);
        }
    }
    let out: Map<String, Value> = builds
        .into_iter()
        .map(|(name, build)| {
            let guarded = |count: u64| (build.observed_windows > 0).then_some(count);
            (
                name,
                json!({
                    "attempts_sealed": build.sealed,
                    "attempts_failed": build.failed,
                    "mean_fps": mean(&build.fps),
                    "one_percent_low_fps": mean(&build.one_percent_low),
                    "game_p99_frame_ms": mean(&build.p99_ms),
                    "stutter_p99_frame_ms": mean(&build.stutter_p99_ms),
                    "observed_windows": build.observed_windows,
                    "thermal_degraded_windows": guarded(build.thermal_degraded),
                    "cpu_power_limited_windows": guarded(build.cpu_power_limited),
                    "gpu_power_limited_windows": guarded(build.gpu_power_limited),
                    "peak_cpu_millidegrees": build.peak_cpu_mc,
                    "peak_gpu_millidegrees": build.peak_gpu_mc,
                }),
            )
        })
        .collect();
    (!out.is_empty()).then_some(Value::Object(out))
}

/// The figures of the study in `dir`; `None` when its journal or evidence cannot be read whole.
pub(super) fn of(dir: &File, uid: u32) -> Option<Value> {
    let intent: ResearchIntentV1 =
        serde_json::from_slice(&read_private(dir, "intent.json", uid).ok()?).ok()?;
    let open = |name: &str| crate::syscall::openat_dir_nofollow(dir.as_fd(), name).ok();
    let journal = ResearchJournal::open(
        OwnedFd::from(File::from(open("journal")?)),
        intent.uid,
        build_schedule(&intent).ok()?,
    )
    .ok()?;
    let records = journal.verify().ok()?;
    let evidence = read_evidence(&File::from(open("evidence")?), uid).ok()?;
    let windows = archive::read_array(dir, WINDOWS_FILE, uid)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    summarize(&records, &evidence, &windows)
}

#[cfg(test)]
#[path = "secondary_metrics_tests.rs"]
mod tests;
