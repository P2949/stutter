//! The secondary figures of a study, per build (PLAN P5): beside the primary metric a verdict is judged on, what the
//! sealed records show of mean and 1%-low FPS, the frame tail the game reported and the one Stutter measured, failed
//! attempts, and thermal and power state. Descriptive only: nothing here changes a verdict. A figure with no
//! population is absent, never zero.
//!
//! Frame, thermal and power figures are of sealed outcomes, not of all exposure: a try that did not complete is
//! counted as failed and contributes nothing else, and only the windows of the process a completed attempt's evidence
//! names are counted.

use std::{
    collections::BTreeMap,
    fs::File,
    os::fd::{AsFd, OwnedFd},
};

use serde_json::{Map, Value, json};

use super::super::{
    AttemptOutcome, AttemptRecord, ResearchIntentV1, ResearchJournal,
    child_verify_rules::processes_of,
    driver::build_schedule,
    report::AttemptEvidenceV1,
    report_store::{read_evidence, read_private},
    resident_observer::{WINDOWS_FILE, archive},
    thermal::ThermalContext,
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
    outside_cpu_percent: Vec<f64>,
    gpu_watts: Vec<f64>,
}

/// The host's CPU busy time over the attempt that was not the game process's, as a share of all CPU time. That
/// includes wineserver and the other Wine processes the build itself needs, so it is shown and not ranked.
fn outside_cpu_percent(thermal: &ThermalContext) -> Option<f64> {
    let (start, end) = (thermal.start, thermal.end);
    let busy = end.cpu_busy_ticks?.checked_sub(start.cpu_busy_ticks?)?;
    let total = end.cpu_total_ticks?.checked_sub(start.cpu_total_ticks?)?;
    let outside = busy.checked_sub(end.game_cpu_ticks?)?;
    (total > 0).then(|| outside as f64 * 100.0 / total as f64)
}

/// The sample standard deviation of the runs as a percentage of their mean; one run shows no variation.
fn variation_percent(values: &[f64]) -> Value {
    if values.len() < 2 {
        return Value::Null;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let squares: f64 = values.iter().map(|value| (value - mean).powi(2)).sum();
    json!((squares / (values.len() - 1) as f64).sqrt() * 100.0 / mean)
}

fn mean(values: &[f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    json!({ "mean": values.iter().sum::<f64>() / values.len() as f64, "runs": values.len() })
}

/// What the resident windows of one game process of a slot show, folded as each window is read so no archive is held whole.
#[derive(Default)]
struct Tally {
    observed: u64,
    stutter_p99_ms: Vec<f64>,
    thermal_degraded: u64,
    cpu_power_limited: u64,
    gpu_power_limited: u64,
}

/// The slot and the game process, by PID and start time, a window was observed on. A retry of a slot is another
/// process.
type Incarnation = (u32, u32, u64);

fn add_window(tallies: &mut BTreeMap<Incarnation, Tally>, window: &Value) {
    let Some(attempt) = window["attempt"]
        .as_u64()
        .and_then(|attempt| u32::try_from(attempt).ok())
    else {
        return;
    };
    let (Some(pid), Some(start_ticks)) = (
        window["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok()),
        window["start_ticks"].as_u64(),
    ) else {
        return;
    };
    let guards = &window["guards"];
    if guards.is_null() {
        return;
    }
    let tally = tallies.entry((attempt, pid, start_ticks)).or_default();
    tally.observed += 1;
    if let Some(tail) = guards["frame_p99_ms"].as_f64()
        && guards["frame_samples"].as_u64().is_some_and(|n| n > 0)
    {
        tally.stutter_p99_ms.push(tail);
    }

    tally.thermal_degraded += u64::from(guards["thermal_degraded"] == true);
    tally.cpu_power_limited += u64::from(guards["cpu_power_limited"] == true);
    tally.gpu_power_limited += u64::from(guards["gpu_power_limited"] == true);
}

fn summarize(
    records: &[AttemptRecord],
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    windows: &BTreeMap<Incarnation, Tally>,
) -> Option<Value> {
    let sealed: BTreeMap<u32, Incarnation> = processes_of(evidence)
        .into_iter()
        .map(|p| (p.slot, (p.slot, p.pid.as_u32(), p.start_ticks)))
        .collect();
    let mut builds: BTreeMap<String, Build> = BTreeMap::new();
    for record in records {
        let name = serde_json::to_value(record.slot.arm)
            .ok()?
            .as_str()?
            .to_owned();
        let build = builds.entry(name).or_default();
        build.sealed += 1;
        // A slot sealed as failed has no evidence of its own. Its interrupted tries are not journal records here.
        if !matches!(record.outcome, AttemptOutcome::Completed { .. }) {
            build.failed += 1;
            continue;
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
                build
                    .outside_cpu_percent
                    .extend(outside_cpu_percent(&thermal));
                build
                    .gpu_watts
                    .extend(thermal.end.gpu_power_mw.map(|mw| f64::from(mw) / 1000.0));
            }
        }
        if let Some(tally) = sealed.get(&index).and_then(|process| windows.get(process)) {
            build.observed_windows += tally.observed;
            build.stutter_p99_ms.extend(&tally.stutter_p99_ms);

            build.thermal_degraded += tally.thermal_degraded;
            build.cpu_power_limited += tally.cpu_power_limited;
            build.gpu_power_limited += tally.gpu_power_limited;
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
                    "fps_variation_percent": variation_percent(&build.fps),
                    "outside_cpu_percent": mean(&build.outside_cpu_percent),
                    "gpu_watts": mean(&build.gpu_watts),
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
    // Each window is folded and let go as it is read: the archive may be far larger than one decoded value.
    let mut windows = BTreeMap::new();
    if let Err(error) = archive::for_each_chunk(
        dir,
        WINDOWS_FILE,
        uid,
        archive::MAX_ARCHIVE_BYTES,
        |_, window| {
            add_window(&mut windows, &window);
            Ok(())
        },
    ) {
        // A study that kept no window has figures without them. One whose windows are there but damaged has none at
        // all, so that damage never reads as "nothing was observed".
        if !error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
        {
            log::warn!("secondary_metrics_windows_damaged err={error:#}");
            return None;
        }
        windows.clear();
    }
    summarize(&records, &evidence, &windows)
}

/// Whether `value` is the shape `of` produces: the redacted export takes nothing else. A mean is its value and the
/// number of runs behind it.
pub(crate) fn is_typed(value: &Value) -> bool {
    const COUNTS: [&str; 3] = ["attempts_sealed", "attempts_failed", "observed_windows"];
    const MEANS: [&str; 6] = [
        "mean_fps",
        "one_percent_low_fps",
        "game_p99_frame_ms",
        "stutter_p99_frame_ms",
        "outside_cpu_percent",
        "gpu_watts",
    ];
    const NUMBERS: [&str; 1] = ["fps_variation_percent"];
    const OPTIONAL_COUNTS: [&str; 5] = [
        "thermal_degraded_windows",
        "cpu_power_limited_windows",
        "gpu_power_limited_windows",
        "peak_cpu_millidegrees",
        "peak_gpu_millidegrees",
    ];
    let mean = |value: &Value| {
        value.as_object().is_some_and(|mean| {
            mean.len() == 2
                && mean.get("mean").is_some_and(Value::is_number)
                && mean.get("runs").is_some_and(Value::is_u64)
        })
    };
    let Some(builds) = value.as_object() else {
        return false;
    };
    builds.values().all(|row| {
        row.as_object().is_some_and(|row| {
            let all = |keys: &[&str], holds: &dyn Fn(&Value) -> bool| {
                keys.iter().all(|key| row.get(*key).is_some_and(holds))
            };
            row.len() == COUNTS.len() + MEANS.len() + NUMBERS.len() + OPTIONAL_COUNTS.len()
                && all(&COUNTS, &Value::is_u64)
                && all(&MEANS, &|value| value.is_null() || mean(value))
                && all(&NUMBERS, &|value| value.is_null() || value.is_number())
                && all(&OPTIONAL_COUNTS, &|value| value.is_null() || value.is_u64())
        })
    })
}

#[cfg(test)]
#[path = "secondary_metrics_tests.rs"]
mod tests;
