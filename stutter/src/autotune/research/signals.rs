//! PLAN.md 7.1 `Signals{provider, clock, unit, population, sample floor, drops, quality, source epoch}`: one row per
//! signal of each attempt, derived from what the study sealed: the telemetry receipts and the raw resident windows. An
//! absent figure is `Unavailable`, never zero. The driver-stage present timing feedback (PLAN 8.1) is never requested
//! by this build, so it reads `Unavailable` with the reason `NotRequested` even where the driver advertises it; the
//! frame rows are application present calls and claim nothing about display.

use std::{collections::BTreeMap, fs::File, os::fd::AsFd};

use serde_json::{Value, json};

use super::{
    child_verify::AttemptProcess,
    child_verify_rules::{processes_of, receipt_eligible, window_frames},
    quality::{MIN_DIRECT_FRAMES, MIN_RUNNABLE_EVENTS},
    report::AttemptEvidenceV1,
    report_store::{read_evidence, read_private},
    resident_observation::MIN_SAMPLES,
    resident_observer::{WINDOWS_FILE, archive},
};

pub(crate) const SIGNALS: [&str; 11] = [
    "frames",
    "native_benchmark",
    "runnable_latency",
    "cpu_activity",
    "gpu_activity",
    "pressure_stall",
    "gpu_busy",
    "gpu_power",
    "cpu_temperature",
    "gpu_temperature",
    "driver_present_timing",
];
pub(crate) const PROVIDERS: [&str; 7] = [
    "application_present_source",
    "game_benchmark",
    "scheduler_probe",
    "resident_runtime",
    "gpu_sysfs",
    "hwmon",
    "vk_ext_present_timing",
];
pub(crate) const CLOCKS: [&str; 4] = ["monotonic_aligned", "monotonic_unaligned", "game", "none"];
pub(crate) const UNITS: [&str; 7] = [
    "frames",
    "fps",
    "events",
    "samples",
    "percent",
    "milliwatts",
    "millicelsius",
];
/// Beside these, a frame source's own verdict (`telemetry_observer`).
pub(crate) const QUALITIES: [&str; 5] = [
    "Recorded",
    "Unattested",
    "Unavailable",
    "BelowFloor",
    "Lossy",
];
pub(crate) const REASONS: [&str; 1] = ["NotRequested"];

struct Row {
    signal: &'static str,
    provider: &'static str,
    clock: &'static str,
    unit: Option<&'static str>,
    population: Option<u64>,
    floor: Option<u64>,
    dropped: Option<u64>,
    quality: String,
    epoch: Option<u64>,
    reason: Option<&'static str>,
}

impl Row {
    fn new(signal: &'static str, provider: &'static str, unit: &'static str) -> Self {
        Self {
            signal,
            provider,
            clock: "none",
            unit: Some(unit),
            population: None,
            floor: None,
            dropped: None,
            quality: "Unavailable".to_owned(),
            epoch: None,
            reason: None,
        }
    }

    fn reading(
        signal: &'static str,
        provider: &'static str,
        unit: &'static str,
        read: bool,
    ) -> Self {
        let mut row = Self::new(signal, provider, unit);
        if read {
            row.quality = "Recorded".to_owned();
        }
        row
    }

    fn value(self, slot: u32) -> Value {
        json!({
            "slot": slot, "signal": self.signal, "provider": self.provider, "clock": self.clock,
            "unit": self.unit, "population": self.population, "floor": self.floor, "dropped": self.dropped,
            "quality": self.quality, "source_epoch": self.epoch, "reason": self.reason,
        })
    }
}

/// The slot's frame row from its last telemetry receipt (a retried slot's earlier receipts belong to earlier tries).
/// The floor is on the frames inside the attempt's own window, and `Eligible` is read only where the verifier's rule
/// holds for the slot's receipts.
fn frames(receipts: &[Value], process: Option<&AttemptProcess>) -> Row {
    let mut row = Row::new("frames", "application_present_source", "frames");
    row.floor = Some(MIN_DIRECT_FRAMES);
    // A receipt that never saw the source has no figures, not zero ones.
    let Some(receipt) = receipts
        .last()
        .filter(|receipt| receipt["snapshots"].as_u64().is_some_and(|seen| seen > 0))
    else {
        return row;
    };
    row.clock = if receipt["clock_alignment_ns"].is_u64() {
        "monotonic_aligned"
    } else {
        "monotonic_unaligned"
    };
    row.population = process.and_then(|process| window_frames(receipt, process));
    row.dropped = receipt["dropped_frames"]
        .as_u64()
        .zip(receipt["unexplained_gaps"].as_u64())
        .map(|(dropped, gaps)| dropped.saturating_add(gaps));
    if let Some(verdict) = receipt["frame_verdict"].as_str() {
        row.quality = verdict.to_owned();
    }
    let mine: Vec<&Value> = receipts.iter().collect();
    if row.quality == "Eligible" && !receipt_eligible(&mine, process) {
        row.quality = if row.population.is_some_and(|held| held < MIN_DIRECT_FRAMES) {
            "BelowFloor"
        } else {
            "Unattested"
        }
        .to_owned();
    }
    row.epoch = receipt["source_generation"].as_u64();
    row
}

/// What the raw resident window of one attempt counted.
#[derive(Clone, Copy)]
struct Window {
    pid: u64,
    start_ticks: u64,
    events: Option<u64>,
    lost: u64,
    cpu: u64,
    gpu: u64,
    psi: u64,
}

impl Window {
    fn of(raw: &Value) -> Option<(u32, Self)> {
        let count = |key: &str| raw[key].as_u64();
        // Lost as the resident observation counts it: dropped events, unusable intervals and a second game process.
        let lost = count("lost_events")?
            .saturating_add(count("invalid_intervals")?)
            .saturating_add(u64::from(raw["target_changed"].as_bool()?));
        let window = Self {
            pid: count("pid")?,
            start_ticks: count("start_ticks")?,
            events: raw["histogram"].as_array().and_then(|buckets| {
                buckets.iter().try_fold(0u64, |total, bucket| {
                    total.checked_add(bucket["count"].as_u64()?)
                })
            }),
            lost,
            cpu: count("cpu_samples")?,
            gpu: count("gpu_samples")?,
            psi: count("psi_samples")?,
        };
        Some((u32::try_from(count("attempt")?).ok()?, window))
    }
}

/// The completed process's one window (two for it would each be a partial count); for an attempt that named none, its
/// last one.
fn window_of<'a>(windows: &'a [Window], process: Option<&AttemptProcess>) -> Option<&'a Window> {
    let Some(process) = process else {
        return windows.last();
    };
    let mut mine = windows.iter().filter(|window| {
        window.pid == u64::from(process.pid.as_u32()) && window.start_ticks == process.start_ticks
    });
    mine.next().filter(|_| mine.next().is_none())
}

fn counted(mut row: Row, population: Option<u64>, floor: u64, lost: Option<u64>) -> Row {
    row.floor = Some(floor);
    let (Some(population), Some(lost)) = (population, lost) else {
        return row;
    };
    row.clock = "monotonic_unaligned";
    row.population = Some(population);
    row.dropped = Some(lost);
    row.quality = if lost > 0 {
        "Lossy"
    } else if population < floor {
        "BelowFloor"
    } else {
        "Recorded"
    }
    .to_owned();
    row
}

fn resident(window: Option<&Window>) -> Vec<Row> {
    let lost = window.map(|window| window.lost);
    let mut rows = vec![counted(
        Row::new("runnable_latency", "scheduler_probe", "events"),
        window.and_then(|window| window.events),
        MIN_RUNNABLE_EVENTS,
        lost,
    )];
    for (signal, samples) in [
        ("cpu_activity", window.map(|window| window.cpu)),
        ("gpu_activity", window.map(|window| window.gpu)),
        ("pressure_stall", window.map(|window| window.psi)),
    ] {
        rows.push(counted(
            Row::new(signal, "resident_runtime", "samples"),
            samples,
            MIN_SAMPLES,
            lost,
        ));
    }
    rows
}

fn rows(
    slot: u32,
    evidence: &AttemptEvidenceV1,
    receipts: &[Value],
    process: Option<&AttemptProcess>,
    window: Option<&Window>,
) -> Vec<Value> {
    let mut rows = vec![frames(receipts, process)];
    rows.extend(resident(window));
    // A long session has no benchmark result to describe.
    if evidence.long_session.is_none() {
        let mut row = Row::new("native_benchmark", "game_benchmark", "fps");
        row.clock = "game";
        row.quality = if evidence.native_completion.is_some() {
            "Recorded"
        } else {
            "Unattested"
        }
        .to_owned();
        rows.push(row);
    }
    // The end reading: the medians are over the benchmark's own window.
    let end = evidence.thermal.map(|thermal| thermal.end);
    rows.push(Row::reading(
        "gpu_busy",
        "gpu_sysfs",
        "percent",
        end.is_some_and(|end| end.gpu_busy_percent.is_some()),
    ));
    rows.push(Row::reading(
        "gpu_power",
        "gpu_sysfs",
        "milliwatts",
        end.is_some_and(|end| end.gpu_power_mw.is_some()),
    ));
    rows.push(Row::reading(
        "cpu_temperature",
        "hwmon",
        "millicelsius",
        end.is_some_and(|end| end.cpu_mc.is_some()),
    ));
    rows.push(Row::reading(
        "gpu_temperature",
        "hwmon",
        "millicelsius",
        end.is_some_and(|end| end.gpu_mc.is_some()),
    ));
    let mut present = Row::new("driver_present_timing", "vk_ext_present_timing", "frames");
    present.unit = None;
    present.reason = Some("NotRequested");
    rows.push(present);
    rows.into_iter().map(|row| row.value(slot)).collect()
}

/// The signal rows of every attempt of the study in `dir` that sealed evidence; `None` when none did or it cannot be
/// read.
pub(crate) fn of(dir: &File, uid: u32) -> Option<Value> {
    let evidence_dir =
        File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), "evidence").ok()?);
    let evidence = read_evidence(&evidence_dir, uid).ok()?;
    let mut receipts: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    let recorded: Option<Vec<Value>> = read_private(dir, "telemetry-receipts.json", uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    for receipt in recorded.into_iter().flatten() {
        if let Some(slot) = receipt["attempt"]
            .as_u64()
            .and_then(|slot| u32::try_from(slot).ok())
        {
            receipts.entry(slot).or_default().push(receipt);
        }
    }
    let mut windows: BTreeMap<u32, Vec<Window>> = BTreeMap::new();
    let read = archive::for_each_chunk(
        dir,
        WINDOWS_FILE,
        uid,
        archive::MAX_ARCHIVE_BYTES,
        |_, raw| {
            if let Some((slot, window)) = Window::of(&raw) {
                windows.entry(slot).or_default().push(window);
            }
            Ok(())
        },
    );
    // An archive that does not verify whole gives no figures at all.
    if read.is_err() {
        windows.clear();
    }
    let processes = processes_of(&evidence);
    let all: Vec<Value> = evidence
        .iter()
        .flat_map(|(slot, evidence)| {
            let process = processes.iter().find(|process| process.slot == *slot);
            // The completed process's own window; for an attempt that named none, its last one.
            let window = windows
                .get(slot)
                .and_then(|windows| window_of(windows, process));
            rows(
                *slot,
                evidence,
                receipts.get(slot).map_or(&[], Vec::as_slice),
                process,
                window,
            )
        })
        .collect();
    (!all.is_empty()).then(|| all.into())
}

/// Whether `value` is the shape `of` produces; the redacted export takes nothing else.
pub(crate) fn is_typed(value: &Value) -> bool {
    const KEYS: [&str; 11] = [
        "slot",
        "signal",
        "provider",
        "clock",
        "unit",
        "population",
        "floor",
        "dropped",
        "quality",
        "source_epoch",
        "reason",
    ];
    let among = |value: &Value, names: &[&str]| value.as_str().is_some_and(|v| names.contains(&v));
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            row.as_object().is_some_and(|row| {
                row.len() == KEYS.len() && KEYS.iter().all(|key| row.contains_key(*key))
            }) && row["slot"].is_u64()
                && among(&row["signal"], &SIGNALS)
                && among(&row["provider"], &PROVIDERS)
                && among(&row["clock"], &CLOCKS)
                && (row["reason"].is_null() || among(&row["reason"], &REASONS))
                && (row["unit"].is_null() || among(&row["unit"], &UNITS))
                && ["population", "floor", "dropped", "source_epoch"]
                    .iter()
                    .all(|key| row[*key].is_null() || row[*key].is_u64())
                && (among(&row["quality"], &QUALITIES)
                    || among(&row["quality"], &super::telemetry_observer::VERDICTS))
        })
    })
}

#[cfg(test)]
#[path = "signals_tests.rs"]
mod tests;
