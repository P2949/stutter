//! Stutter's own monitoring as a study treatment (PLAN CP-OBS-OVERHEAD): the same build measured with the controller's
//! monitor stopped (off) and running (on). The study asks through this switch; the resident session loop alone stops and
//! restarts the monitor and reports what it did, and counts the interval events it delivers. An attempt is proven by what
//! was recorded at its launch and at its seal: off means stopped at both, never restarted between and no interval
//! delivered; on means running at both, never restarted and intervals delivered. Health stops do not depend on the
//! monitor (the GPU reset scan reads the kernel journal) and stay in force either way.

use std::{
    collections::BTreeMap,
    fs::File,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};

use super::{
    ResearchFactor, ResearchIntentV1, Treatment,
    child_study::{ChildStudy, Stage},
    functional_probe::Functional,
    report::AttemptEvidenceV1,
};

pub(crate) const FILE: &str = "observation-switch.json";

#[derive(Debug, Default)]
pub struct MonitorSwitch {
    wanted_off: bool,
    state: Observed,
}

/// What the session loop has done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub off: bool,
    /// How many times the monitor has been started again.
    pub restarts: u64,
    /// Interval events delivered to the controller.
    pub intervals: u64,
    /// CPU time of the controller process, in clock ticks, when read (filled by whoever reads it).
    pub cpu_ticks: u64,
}

pub type SharedMonitorSwitch = Arc<Mutex<MonitorSwitch>>;

impl MonitorSwitch {
    pub fn want_off(&mut self, off: bool) {
        self.wanted_off = off;
    }

    pub fn wanted_off(&self) -> bool {
        self.wanted_off
    }

    pub fn observed(&self) -> Observed {
        self.state
    }

    pub fn stopped(&mut self) {
        self.state.off = true;
    }

    pub fn restarted(&mut self) {
        self.state.off = false;
        self.state.restarts += 1;
    }

    pub fn interval(&mut self) {
        self.state.intervals += 1;
    }
}

/// One attempt's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttemptObservation {
    pub slot: u32,
    pub treatment: Treatment,
    /// The monitor was in the treatment's state at launch and at seal and was never restarted between.
    pub steady: bool,
    pub intervals: u64,
    /// CPU time the controller process used between launch and seal, in clock ticks: its own threads only, not the
    /// kernel's time in its probes nor the root worker.
    pub controller_cpu_ticks: u64,
}

/// The record of an attempt from what the session had done at its launch and at its seal.
pub(crate) fn attempt(
    slot: u32,
    treatment: Treatment,
    launch: Observed,
    seal: Observed,
) -> AttemptObservation {
    let off = treatment == Treatment::Off;
    AttemptObservation {
        slot,
        treatment,
        steady: launch.off == off && seal.off == off && launch.restarts == seal.restarts,
        intervals: seal.intervals.saturating_sub(launch.intervals),
        controller_cpu_ticks: seal.cpu_ticks.saturating_sub(launch.cpu_ticks),
    }
}

pub(crate) fn record_bytes(rows: &[AttemptObservation]) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(rows)?)
}

/// Whether the record names exactly the completed slots with their scheduled sides, each in its side's state with the
/// intervals that state allows, and both sides ran.
pub(crate) fn proven<T>(
    bytes: &[u8],
    completed: &BTreeMap<u32, T>,
    intent: &ResearchIntentV1,
) -> bool {
    let Ok(rows) = serde_json::from_slice::<Vec<AttemptObservation>>(bytes) else {
        return false;
    };
    let Ok(Some(schedule)) = super::treatment::treatments_of(intent) else {
        return false;
    };
    let by_slot: BTreeMap<u32, &AttemptObservation> =
        rows.iter().map(|row| (row.slot, row)).collect();
    by_slot.len() == rows.len()
        && completed.keys().all(|slot| {
            by_slot.get(slot).is_some_and(|row| {
                schedule.get(*slot as usize) == Some(&row.treatment)
                    && row.steady
                    && (row.intervals == 0) == (row.treatment == Treatment::Off)
            })
        })
        && [Treatment::Off, Treatment::On].iter().all(|side| {
            completed
                .keys()
                .any(|slot| schedule.get(*slot as usize) == Some(side))
        })
}

/// A factor whose proof is the study's own record, not a mapped backend: a game setting or the monitor itself.
pub(super) fn proven_by_record(factor: ResearchFactor) -> bool {
    factor == ResearchFactor::StutterObservation || super::native_settings::is_native(factor)
}

/// Whether the study switches the monitor.
pub(super) fn observes(study: &ChildStudy) -> bool {
    study.stage == Stage::Feature(ResearchFactor::StutterObservation)
}

/// The activation, function and stage evidence of a study proven by its own record, from sealed files alone, so the live
/// outcome and the offline replay agree; `None` for any other study.
pub(super) fn judged_record(
    dir: &File,
    uid: u32,
    study: &ChildStudy,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    settings: &[String],
    intent: &ResearchIntentV1,
) -> Option<(Option<bool>, Option<Functional>, bool)> {
    if let Some(factor) = super::native_settings::factor_of(study) {
        let (activation, functional) =
            super::native_settings::judged(factor, evidence, settings, intent);
        let proven = super::native_settings::proven(activation, functional);
        return Some((activation, functional, proven));
    }
    if !observes(study) {
        return None;
    }
    let switched = super::report_store::read_private(dir, FILE, uid)
        .is_ok_and(|bytes| proven(&bytes, evidence, intent));
    Some((Some(switched), None, switched))
}

/// This process's user plus system time in clock ticks, zero when unreadable.
pub(super) fn own_cpu_ticks() -> u64 {
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|stat| {
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
            Some(fields.next()?.parse::<u64>().ok()? + fields.next()?.parse::<u64>().ok()?)
        })
        .unwrap_or(0)
}

/// The study's record as the final report states it: each side's mean controller CPU ticks per attempt.
pub(super) fn described(dir: &File, uid: u32) -> Option<serde_json::Value> {
    let bytes = super::report_store::read_private(dir, FILE, uid).ok()?;
    let rows: Vec<AttemptObservation> = serde_json::from_slice(&bytes).ok()?;
    let mean = |side: Treatment| {
        let ticks: Vec<u64> = rows
            .iter()
            .filter(|row| row.treatment == side && row.steady)
            .map(|row| row.controller_cpu_ticks)
            .collect();
        (!ticks.is_empty()).then(|| ticks.iter().sum::<u64>() as f64 / ticks.len() as f64)
    };
    Some(serde_json::json!({
        "controller_cpu_ticks_per_attempt_off": mean(Treatment::Off),
        "controller_cpu_ticks_per_attempt_on": mean(Treatment::On),
        "note": "the controller process only: not the kernel's time in its probes nor the root worker",
    }))
}

#[cfg(test)]
#[path = "monitor_switch_tests.rs"]
mod tests;
