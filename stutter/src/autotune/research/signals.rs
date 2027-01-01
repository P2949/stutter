//! PLAN.md 7.1 `Signals{provider, clock, unit, population, sample floor, drops, quality, source epoch}`: one row per
//! signal of each attempt, derived from what the study sealed. An absent figure is `Unavailable`, never zero. The
//! driver-stage present timing feedback (PLAN 8.1) is never requested by this build, so it reads `NotRequested` even
//! where the driver advertises it; the frame rows are application present calls and claim nothing about display.

use std::{collections::BTreeMap, fs::File, os::fd::AsFd};

use serde_json::{Value, json};

use super::{
    quality::{MIN_DIRECT_FRAMES, MIN_RUNNABLE_EVENTS},
    report::AttemptEvidenceV1,
    report_store::{read_evidence, read_private},
};

pub(crate) const SIGNALS: [&str; 8] = [
    "frames",
    "native_benchmark",
    "runnable_latency",
    "gpu_busy",
    "gpu_power",
    "cpu_temperature",
    "gpu_temperature",
    "driver_present_timing",
];
pub(crate) const PROVIDERS: [&str; 6] = [
    "application_present_source",
    "game_benchmark",
    "scheduler_probe",
    "gpu_sysfs",
    "hwmon",
    "vk_ext_present_timing",
];
pub(crate) const CLOCKS: [&str; 4] = ["monotonic_aligned", "monotonic_unaligned", "game", "none"];
pub(crate) const UNITS: [&str; 6] = [
    "frames",
    "fps",
    "events",
    "percent",
    "milliwatts",
    "millicelsius",
];
/// Beside these, a frame source's own verdict (`telemetry_observer`).
pub(crate) const QUALITIES: [&str; 6] = [
    "Recorded",
    "Unattested",
    "Unavailable",
    "NotRequested",
    "BelowFloor",
    "Lossy",
];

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
            "quality": self.quality, "source_epoch": self.epoch,
        })
    }
}

/// The slot's frame row from its last telemetry receipt: a retried slot's earlier receipts belong to earlier tries.
fn frames(receipt: Option<&Value>) -> Row {
    let mut row = Row::new("frames", "application_present_source", "frames");
    row.floor = Some(MIN_DIRECT_FRAMES);
    let Some(receipt) = receipt else {
        return row;
    };
    row.clock = if receipt["clock_alignment_ns"].is_u64() {
        "monotonic_aligned"
    } else {
        "monotonic_unaligned"
    };
    row.population = receipt["frames"].as_u64();
    row.dropped = receipt["dropped_frames"]
        .as_u64()
        .zip(receipt["unexplained_gaps"].as_u64())
        .map(|(dropped, gaps)| dropped.saturating_add(gaps));
    if let Some(verdict) = receipt["frame_verdict"].as_str() {
        row.quality = verdict.to_owned();
    }
    row.epoch = receipt["source_generation"].as_u64();
    row
}

fn runnable(observation: Option<&Value>) -> Row {
    let mut row = Row::new("runnable_latency", "scheduler_probe", "events");
    row.floor = Some(MIN_RUNNABLE_EVENTS);
    let Some((events, lost)) = observation.and_then(|one| {
        one["runnable_events"]
            .as_u64()
            .zip(one["runnable_lost"].as_u64())
    }) else {
        return row;
    };
    row.clock = "monotonic_unaligned";
    row.population = Some(events);
    row.dropped = Some(lost);
    row.quality = if lost > 0 {
        "Lossy"
    } else if events < MIN_RUNNABLE_EVENTS {
        "BelowFloor"
    } else {
        "Recorded"
    }
    .to_owned();
    row
}

fn rows(
    slot: u32,
    evidence: &AttemptEvidenceV1,
    receipt: Option<&Value>,
    observation: Option<&Value>,
) -> Vec<Value> {
    let mut rows = vec![frames(receipt), runnable(observation)];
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
    present.quality = "NotRequested".to_owned();
    rows.push(present);
    rows.into_iter().map(|row| row.value(slot)).collect()
}

/// The signal rows of every attempt of the study in `dir` that sealed evidence; `None` when none did or it cannot be
/// read.
pub(crate) fn of(dir: &File, uid: u32) -> Option<Value> {
    let evidence_dir =
        File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), "evidence").ok()?);
    let evidence = read_evidence(&evidence_dir, uid).ok()?;
    let json_of = |name: &str| -> Option<Value> {
        serde_json::from_slice(&read_private(dir, name, uid).ok()?).ok()
    };
    let receipts = json_of("telemetry-receipts.json");
    let observed = json_of(super::resident_observation::FILE);
    let by_slot = |list: Option<&Value>, key: &str| -> BTreeMap<u32, Value> {
        list.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| Some((u32::try_from(item[key].as_u64()?).ok()?, item.clone())))
            .collect()
    };
    let receipts = by_slot(receipts.as_ref(), "attempt");
    let observed = by_slot(observed.as_ref().map(|record| &record["attempts"]), "slot");
    let all: Vec<Value> = evidence
        .iter()
        .flat_map(|(slot, evidence)| rows(*slot, evidence, receipts.get(slot), observed.get(slot)))
        .collect();
    (!all.is_empty()).then(|| all.into())
}

/// Whether `value` is the shape `of` produces; the redacted export takes nothing else.
pub(crate) fn is_typed(value: &Value) -> bool {
    const KEYS: [&str; 10] = [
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
