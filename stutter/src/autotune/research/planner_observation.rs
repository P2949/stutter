//! A justified abstention is a claim about the controller's planner, so it rests on what the planner saw: for every
//! completed attempt of an action study, the resident planner's own evaluations of the game process over a window
//! inside that attempt, from a direct source with nothing lost, and no candidate for the authorized action in any of
//! them. The absence of receipts alone is not evidence that no action was indicated (a controller that never ran, or
//! never saw the game, also leaves none). The record is produced by the resident runtime during a physical run;
//! nothing here fabricates one.

use serde::Deserialize;
use serde_json::Value;

use super::{ResearchAction, action_latency::IdentityRef, child_verify::AttemptProcess};
use crate::autotune::planning::{denial::CandidateDenyReason, model::PlannerSummary};

/// The file, beside the study, holding the planner's per-attempt observations.
pub const FILE: &str = "planner-observation.json";
/// Evaluations of an attempt below which the planner cannot be said to have watched it.
pub const MIN_EVALUATIONS: u64 = 10;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    slot: u32,
    process: IdentityRef,
    start_unix: u64,
    end_unix: u64,
    /// Planning passes that considered the game process in the window.
    evaluations: u64,
    /// Passes that produced a candidate for the authorized action.
    candidates: u64,
    /// Passes that ran but denied every authorized action: a refusal, not an indication that none was needed.
    #[serde(default)]
    denied: u64,

    lost: u64,
    source_quality: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    action: String,
    attempts: Vec<Entry>,
}

/// Actions of one window that were refused, by who refused them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Refusals {
    /// Planning passes denied only for another owner of the setting.
    pub by_owner: u64,
    /// Applies the root worker refused before writing anything.
    pub by_worker: u64,
}

/// `None` unless the pass offered nothing because proposals were denied; `Some(true)` when an external owner of the
/// setting (or an unreadable owner state) was the only thing any of them was denied for.
pub(super) fn denial(planner: &PlannerSummary) -> Option<bool> {
    let other = !planner.missing_capabilities.is_empty()
        || !planner.workload_blocked.is_empty()
        || !planner.manual_only_suggestions.is_empty();
    let denied = planner.selected.is_none()
        && planner.eligible_candidates.is_empty()
        && (other
            || !planner.grouped_denials.is_empty()
            || !planner.top_denied_candidates.is_empty());
    denied.then(|| {
        !other
            && !planner.grouped_denials.is_empty()
            && planner
                .grouped_denials
                .iter()
                .all(|group| group.reason == CandidateDenyReason::ExternallyOwnedResource)
    })
}

/// Why the record cannot support a justified abstention of this action over these completed attempts, or `Ok`.
pub fn verify(
    bytes: &[u8],
    action: ResearchAction,
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    let record: Record =
        serde_json::from_slice(bytes).map_err(|_| "PlannerObservationUnreadable")?;
    if record.schema != 1 || record.action != format!("{action:?}") {
        return Err("PlannerObservationForAnotherAction");
    }
    let mut slots: Vec<u32> = record.attempts.iter().map(|entry| entry.slot).collect();
    slots.sort_unstable();
    let mut expected: Vec<u32> = processes.iter().map(|process| process.slot).collect();
    expected.sort_unstable();
    if slots != expected || expected.is_empty() {
        return Err("PlannerObservationNotEveryAttempt");
    }
    for entry in &record.attempts {
        let Some(process) = processes.iter().find(|process| process.slot == entry.slot) else {
            return Err("PlannerObservationNotEveryAttempt");
        };
        if process.pid != entry.process.pid
            || process.start_ticks != entry.process.start_ticks
            || process.uid != entry.process.uid
        {
            return Err("PlannerObservationForAnotherProcess");
        }
        if entry.start_unix < process.started_unix
            || entry.end_unix > process.completed_unix
            || entry.start_unix >= entry.end_unix
        {
            return Err("PlannerObservationOutsideTheAttempt");
        }
        if entry.source_quality != "direct" || entry.lost != 0 {
            return Err("PlannerObservationSourceNotQualified");
        }
        if entry.evaluations < MIN_EVALUATIONS {
            return Err("PlannerObservationTooFewEvaluations");
        }
        if entry.candidates != 0 {
            return Err("PlannerHadACandidate");
        }
        if entry.denied != 0 {
            return Err("PlannerDeniedTheAction");
        }
    }
    Ok(())
}

/// Whether every entry of the sealed `record` is exactly what its attempt's raw window (`resident-windows.json`) counted:
/// the evaluations, the candidates offered of the authorized action, the passes that denied it, the lost events and the
/// source quality, over the part of the window inside the attempt. A summary that differs from its raw source, or an
/// attempt with no raw window, is refused.
pub fn matches_windows(
    bytes: &[u8],
    action: ResearchAction,
    windows: &Value,
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    const WHY: &str = "PlannerObservationNotFromTheWindows";
    let record: Value = serde_json::from_slice(bytes).map_err(|_| WHY)?;
    let windows = windows.as_array().ok_or(WHY)?;
    for entry in record["attempts"].as_array().ok_or(WHY)? {
        let process = processes
            .iter()
            .find(|p| p.slot as u64 == entry["slot"].as_u64().unwrap_or(u64::MAX))
            .ok_or(WHY)?;
        // One window per attempt process: a duplicate would let the first hide the second.
        let mut matching = windows.iter().filter(|w| {
            w["attempt"].as_u64() == Some(u64::from(process.slot))
                && w["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && w["start_ticks"].as_u64() == Some(process.start_ticks)
        });
        let window = matching.next().ok_or(WHY)?;
        if matching.next().is_some() {
            return Err(WHY);
        }
        let counted = |name: &str| window[name].as_u64().ok_or(WHY);
        let candidates = match action {
            ResearchAction::CpuAffinityProfile => counted("affinity_candidates")?,
            ResearchAction::CgroupPlacement => counted("cgroup_candidates")?,
        };
        let lost = counted("lost_events")?.saturating_add(counted("invalid_intervals")?);
        let direct = counted("cpu_samples")? > 0 && lost == 0;
        let (start, end) = (
            counted("started_unix")?.max(process.started_unix),
            counted("ended_unix")?.min(process.completed_unix),
        );
        let same = entry["evaluations"].as_u64() == Some(counted("evaluations")?)
            && entry["candidates"].as_u64() == Some(candidates)
            && entry["denied"].as_u64().unwrap_or(0) == counted("denied_evaluations")?
            && entry["lost"].as_u64() == Some(lost)
            && entry["source_quality"].as_str() == Some(if direct { "direct" } else { "derived" })
            && entry["start_unix"].as_u64() == Some(start)
            && entry["end_unix"].as_u64() == Some(end);
        if !same {
            return Err(WHY);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "planner_observation_tests.rs"]
mod tests;

/// The secondary figures of a study, per build.
#[path = "secondary_metrics.rs"]
pub(crate) mod secondary;

/// What a child study's own files describe beside its result, for the final report: the mapped files that told a
/// feature's treatments apart, and what the planner evaluated, proposed and was denied across the study's resident
/// windows. `None` when the study recorded neither.
pub fn described(studies: &std::fs::File, name: &str, uid: u32) -> Option<serde_json::Value> {
    use std::os::fd::AsFd;
    let dir = crate::syscall::openat_dir_nofollow(studies.as_fd(), name)
        .map(std::fs::File::from)
        .ok()?;
    let mapped = super::report_store::read_private(&dir, super::feature_proof::FILE, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .and_then(|record| super::feature_proof::mapped_difference(&record));
    let planner = {
        let mut totals = PlannerTotals::new();
        super::resident_observer::archive::for_each_chunk(
            &dir,
            super::resident_observer::WINDOWS_FILE,
            uid,
            super::resident_observer::archive::MAX_ARCHIVE_BYTES,
            |_, window| {
                totals.add(&window);
                Ok(())
            },
        )
        .ok()
        .and_then(|_| totals.finish())
    };
    let mut out = serde_json::Map::new();
    if let Some(mapped) = mapped {
        out.insert("mapped_difference".into(), mapped);
    }
    if let Some(planner) = planner {
        out.insert("planner".into(), planner);
    }
    if let Some(observation) = super::monitor_switch::described(&dir, uid) {
        out.insert("observation".into(), observation);
    }
    out.insert(
        "outside_work".into(),
        crate::autotune::research::driver_attempts::outside_work(&dir, uid),
    );
    if let Some(secondary) = secondary::of(&dir, uid) {
        out.insert("secondary".into(), secondary);
    }
    if let Some(signals) = super::signals::of(&dir, uid) {
        out.insert("signals".into(), signals);
    }
    (!out.is_empty()).then(|| out.into())
}

/// The windows' planner counts summed. A window lacking one of them leaves the whole total unstated.
/// The planner's counts summed over every window, folded one window at a time; any window that does not state a count
/// makes the whole sum unstated.
#[derive(Default)]
struct PlannerTotals {
    windows: usize,
    sums: [Option<u64>; 4],
    /// Denials only for another owner and applies the worker refused; a window written before these adds none.
    refused: Refusals,
}

impl PlannerTotals {
    const FIELDS: [&'static str; 4] = [
        "evaluations",
        "denied_evaluations",
        "affinity_candidates",
        "cgroup_candidates",
    ];

    fn new() -> Self {
        Self {
            windows: 0,
            sums: [Some(0); 4],
            refused: Refusals::default(),
        }
    }

    fn add(&mut self, window: &serde_json::Value) {
        self.windows += 1;
        let count = |field: &str| window[field].as_u64().unwrap_or(0);
        self.refused.by_owner = self.refused.by_owner.saturating_add(count("owner_denied"));
        self.refused.by_worker = self
            .refused
            .by_worker
            .saturating_add(count("worker_refused"));
        for (sum, field) in self.sums.iter_mut().zip(Self::FIELDS) {
            *sum = sum
                .zip(window[field].as_u64())
                .map(|(sum, count)| sum.saturating_add(count));
        }
    }

    fn finish(self) -> Option<serde_json::Value> {
        (self.windows > 0).then_some(())?;
        let [evaluations, denied, affinity, cgroup] = self.sums;
        let mut totals = serde_json::json!({
            "windows": self.windows,
            "evaluations": evaluations?,
            "denied_evaluations": denied?,
            "affinity_candidates": affinity?,
            "cgroup_candidates": cgroup?,
        });
        if self.refused.by_owner > 0 {
            totals["owner_denied"] = self.refused.by_owner.into();
        }
        if self.refused.by_worker > 0 {
            totals["worker_refused"] = self.refused.by_worker.into();
        }
        Some(totals)
    }
}

#[cfg(test)]
fn planner_totals(windows: &[serde_json::Value]) -> Option<serde_json::Value> {
    let mut totals = PlannerTotals::new();
    for window in windows {
        totals.add(window);
    }
    totals.finish()
}

#[cfg(test)]
mod totals_tests {
    use serde_json::json;

    use super::planner_totals;

    #[test]
    fn planner_counts_are_summed_whole_or_not_stated() {
        let window = |denied: u64| {
            json!({ "evaluations": 10, "denied_evaluations": denied,
                    "affinity_candidates": 1, "cgroup_candidates": 0 })
        };
        let totals = planner_totals(&[window(2), window(3)]).unwrap();
        assert_eq!(totals["evaluations"], 20);
        assert_eq!(totals["denied_evaluations"], 5);
        assert_eq!(totals["affinity_candidates"], 2);
        assert!(totals.get("owner_denied").is_none());
        let mut owned = window(2);
        owned["owner_denied"] = 2.into();
        owned["worker_refused"] = 1.into();
        let totals = planner_totals(&[owned, window(1)]).unwrap();
        assert_eq!(totals["owner_denied"], 2);
        assert_eq!(totals["worker_refused"], 1);
        assert_eq!(planner_totals(&[]), None);
        assert_eq!(
            planner_totals(&[window(1), json!({ "evaluations": 1 })]),
            None
        );
    }
}
