//! Stutter's own monitoring as a study treatment (PLAN CP-OBS-OVERHEAD): the same build measured with the controller's
//! monitor stopped (off) and running (on). The study asks through this switch; the resident session loop alone stops and
//! restarts the monitor and reports what it did: off once the old monitor has ended, on once the new one has delivered
//! its first event. An attempt is proven by the counters recorded at its launch and at its seal. Health stops do not
//! depend on the monitor (the GPU reset scan reads the kernel journal) and stay in force either way.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};

use super::{
    ResearchFactor, ResearchIntentV1, Treatment, TreatmentSpec,
    child_study::{ChildStudy, Stage},
    functional_probe::Functional,
    monitor_probe::{MonitorProbe, ProbeArm},
    report::AttemptEvidenceV1,
};
use crate::session_events::MonitorEvent;

pub(crate) const FILE: &str = "observation-switch.json";

#[derive(Debug, Default)]
pub struct MonitorSwitch {
    wanted_off: bool,
    wanted_arm: Option<ProbeArm>,
    state: Observed,
}

/// What the session loop has done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// The monitor has ended and no other has been started.
    pub off: bool,
    /// How many times a new monitor has delivered after a stop: the source generation.
    pub restarts: u64,
    /// Interval events delivered to the controller.
    pub intervals: u64,
    /// A stop or restart did not complete; nothing is switched again.
    pub failed: bool,
    /// The probe the monitor now delivering was started with, and how many of that probe's events it delivered in all.
    pub arm: Option<ProbeArm>,
    pub probe_events: u64,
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

    pub fn want_arm(&mut self, arm: Option<ProbeArm>) {
        self.wanted_arm = arm;
    }

    pub fn wanted_arm(&self) -> Option<ProbeArm> {
        self.wanted_arm
    }

    pub fn restarted(&mut self, arm: Option<ProbeArm>) {
        self.state.off = false;
        self.state.arm = arm;
        self.state.restarts += 1;
    }

    pub(crate) fn saw(&mut self, event: &MonitorEvent) {
        if self.state.arm.is_some_and(|arm| arm.probe.sees(event)) {
            self.state.probe_events += 1;
        }
    }

    pub fn interval(&mut self) {
        self.state.intervals += 1;
    }

    pub fn failed(&mut self) {
        self.state.failed = true;
    }
}

/// The counters at one end of an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mark {
    pub off: bool,
    pub generation: u64,
    pub intervals: u64,
    /// The controller process's CPU time in clock ticks; absent when it could not be read, never zero for that.
    pub controller_cpu_ticks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm: Option<ProbeArm>,
    #[serde(default)]
    pub probe_events: u64,
}

impl Mark {
    pub(crate) fn of(observed: Observed, controller_cpu_ticks: Option<u64>) -> Self {
        Self {
            off: observed.off,
            generation: observed.restarts,
            intervals: observed.intervals,
            controller_cpu_ticks,
            arm: observed.arm,
            probe_events: observed.probe_events,
        }
    }
}

/// One completed attempt's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttemptObservation {
    pub slot: u32,
    pub treatment: Treatment,
    pub launch: Mark,
    pub seal: Mark,
    pub duration_ms: u64,
}

impl AttemptObservation {
    /// In its side's state at both ends, one generation throughout, counters that did not run backwards, and intervals
    /// exactly where the side has them. A probe study runs the monitor on both sides: its probe is set to the side's at both
    /// ends, and the probe's events are there exactly where the probe is.
    fn sound(&self, probe: Option<MonitorProbe>) -> bool {
        let on = self.treatment == Treatment::On;
        let off = probe.is_none() && !on;
        let arm = probe.map(|probe| ProbeArm { probe, on });
        self.launch.off == off
            && self.seal.off == off
            && self.launch.arm == arm
            && self.seal.arm == arm
            && self
                .seal
                .probe_events
                .checked_sub(self.launch.probe_events)
                .is_some_and(|seen| (seen > 0) == (probe.is_some() && on))
            && self.launch.generation == self.seal.generation
            && self.duration_ms > 0
            && self
                .seal
                .intervals
                .checked_sub(self.launch.intervals)
                .is_some_and(|delivered| (delivered == 0) == off)
            && match (
                self.launch.controller_cpu_ticks,
                self.seal.controller_cpu_ticks,
            ) {
                (Some(launch), Some(seal)) => seal >= launch,
                _ => true,
            }
    }
}

pub(crate) fn record_bytes(rows: &[AttemptObservation]) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(rows)?)
}

/// The slots proven to have run with the monitor stopped, when the whole record is sound: exactly one row for each
/// completed slot and none besides, each on its scheduled side and sound, counters not running backwards from one
/// attempt to the next, and both sides present. Anything else proves nothing. A probe study stops no side's monitor, so
/// its sound record names no slot.
pub(crate) fn off_slots(
    bytes: &[u8],
    completed: &BTreeSet<u32>,
    intent: &ResearchIntentV1,
) -> Option<BTreeSet<u32>> {
    let rows: Vec<AttemptObservation> = serde_json::from_slice(bytes).ok()?;
    let schedule = super::treatment::treatments_of(intent).ok()??;
    let by_slot: BTreeMap<u32, &AttemptObservation> =
        rows.iter().map(|row| (row.slot, row)).collect();
    let exact = by_slot.len() == rows.len() && by_slot.keys().eq(completed.iter());
    let probe = match intent.treatment {
        Some(TreatmentSpec::Factor(factor)) => MonitorProbe::of(factor),
        _ => None,
    };
    let sound = by_slot
        .values()
        .all(|row| schedule.get(row.slot as usize) == Some(&row.treatment) && row.sound(probe));
    let ordered: Vec<_> = by_slot.values().collect();
    let monotonic = ordered.windows(2).all(|pair| {
        pair[0].seal.generation <= pair[1].launch.generation
            && pair[0].seal.intervals <= pair[1].launch.intervals
            && pair[0].seal.probe_events <= pair[1].launch.probe_events
    });
    let both = [Treatment::Off, Treatment::On]
        .iter()
        .all(|side| by_slot.values().any(|row| row.treatment == *side));
    (exact && sound && monotonic && both).then(|| {
        by_slot
            .values()
            .filter(|row| row.launch.off)
            .map(|row| row.slot)
            .collect()
    })
}

/// `off_slots` of a study directory's own record.
pub(super) fn off_slots_in(
    dir: &File,
    uid: u32,
    completed: &BTreeSet<u32>,
    intent: &ResearchIntentV1,
) -> Option<BTreeSet<u32>> {
    let bytes = super::report_store::read_private(dir, FILE, uid).ok()?;
    off_slots(&bytes, completed, intent)
}

/// A factor whose proof is the study's own record, not a mapped backend: a game setting or the monitor itself.
pub(super) fn proven_by_record(factor: ResearchFactor) -> bool {
    monitors(factor) || super::native_settings::is_native(factor)
}

/// A factor whose treatment is the resident monitor: stopped or running, or one of its probes.
pub(super) fn monitors(factor: ResearchFactor) -> bool {
    factor == ResearchFactor::StutterObservation || MonitorProbe::of(factor).is_some()
}

/// Whether the study switches the monitor.
pub(super) fn observes(study: &ChildStudy) -> bool {
    matches!(study.stage, Stage::Feature(factor) if monitors(factor))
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
    let completed = evidence.keys().copied().collect();
    let switched = off_slots_in(dir, uid, &completed, intent).is_some();
    Some((Some(switched), None, switched))
}

/// This process's user plus system time in clock ticks; `None` when it cannot be read.
pub(super) fn own_cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    Some(fields.next()?.parse::<u64>().ok()? + fields.next()?.parse::<u64>().ok()?)
}

/// The study's record as the final report states it: each side's mean controller CPU ticks per second of attempt. The
/// root worker is not measured and the kernel's time in the probes cannot be, and both say so.
pub(super) fn described(dir: &File, uid: u32) -> Option<serde_json::Value> {
    let bytes = super::report_store::read_private(dir, FILE, uid).ok()?;
    let rows: Vec<AttemptObservation> = serde_json::from_slice(&bytes).ok()?;
    let mean = |side: Treatment| {
        let rates: Option<Vec<f64>> = rows
            .iter()
            .filter(|row| row.treatment == side)
            .map(|row| {
                let ticks = row
                    .seal
                    .controller_cpu_ticks?
                    .checked_sub(row.launch.controller_cpu_ticks?)?;
                (row.duration_ms > 0).then(|| ticks as f64 * 1_000.0 / row.duration_ms as f64)
            })
            .collect();
        // One unreadable attempt leaves the side's figure unavailable.
        rates
            .filter(|rates| !rates.is_empty())
            .map(|rates| rates.iter().sum::<f64>() / rates.len() as f64)
    };
    Some(serde_json::json!({
        "controller_cpu_ticks_per_second_off": mean(Treatment::Off),
        "controller_cpu_ticks_per_second_on": mean(Treatment::On),
        "worker_cpu": "NotMeasured",
        "kernel_probe_cpu": "Unavailable",
    }))
}

#[cfg(test)]
#[path = "monitor_switch_tests.rs"]
mod tests;
