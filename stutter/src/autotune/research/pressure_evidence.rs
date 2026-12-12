//! The raw record of an owned-pressure control, and the receipt rebuilt from it. The receipt used to be a set of claims
//! (`load_owned_by_campaign`, `action_applied`, `restored_independently`) a producer wrote; here none of them is taken on
//! trust. The control leaves its raw account: the load's own lifecycle record, the runnable-latency population counted
//! before the load and the one counted under it (the controller's canonical histogram), the gate's receipt for the action
//! the controller applied under that load and the privileged worker's own export of that transaction. `reconstruct`
//! derives every field of the receipt from them: the load ran and was joined; the populations are valid, one strictly before
//! the load and one inside it; the percentiles are the production objective's own; the action was held inside the loaded
//! window and the worker shows it prepared, applied and restored on that very process; and the kernel state after the
//! restoration is the state before the action.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{LoadRecord, PressureControlReceipt};
use crate::{
    autotune::{
        objective::ObjectiveSignals,
        research::{ResearchAction, child_verify::AttemptProcess, worker_provenance},
    },
    metrics::LatencyHistogramBucket,
};

/// The file, beside the control's receipt, holding the raw record.
pub const EVIDENCE_FILE: &str = "pressure-control-evidence.json";

/// A runnable-delay population counted over `[start_unix, end_unix)` in the canonical layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Population {
    pub start_unix: u64,
    pub end_unix: u64,
    pub histogram: Vec<LatencyHistogramBucket>,
    pub max_ns: u64,
}

/// What the controller did under the load: the gate's receipt of it and the worker's own export of the transaction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRecord {
    pub receipt: Value,
    pub worker_transactions: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PressureControlEvidence {
    pub schema: u32,
    /// The campaign (its intent digest) this control was run for; it proves nothing for another one.
    pub campaign_sha256: String,
    pub binary_sha256: String,
    /// The boot the campaign ran in; the worker's records must be of it.
    pub boot_id: String,
    pub captured_unix: u64,
    pub load: LoadRecord,
    pub baseline: Population,
    pub loaded: Population,
    pub action: ActionRecord,
}

/// The population's event count and its 95th percentile in milliseconds, from the production objective's own histogram
/// reading, or why it is not a valid population.
fn read(population: &Population) -> Result<(u64, f64), &'static str> {
    let mut signals = ObjectiveSignals::default();
    signals.set_runnable_latency_from_histogram(&population.histogram, population.max_ns);
    let events = population
        .histogram
        .iter()
        .try_fold(0u64, |total, bucket| total.checked_add(bucket.count))
        .ok_or("PressurePopulationInvalid")?;
    let p95 = signals
        .runnable_latency_p95_ns
        .filter(|_| population.start_unix < population.end_unix)
        .ok_or("PressurePopulationInvalid")?;
    Ok((events, p95 as f64 / 1_000_000.0))
}

fn action_of(receipt: &Value) -> Option<ResearchAction> {
    match receipt["action"].as_str()? {
        "CpuAffinityProfile" => Some(ResearchAction::CpuAffinityProfile),
        "CgroupPlacement" => Some(ResearchAction::CgroupPlacement),
        _ => None,
    }
}

/// The longest the load may go unread.
const MAX_SAMPLE_GAP_SECONDS: u64 = 30;
/// How far the wall clock and the monotonic clock may disagree over the load.
const MAX_CLOCK_DISAGREEMENT_MS: u64 = 5_000;

/// The load was read from its start to its stop without a long gap, every worker in every reading, and the two clocks
/// agree on how long it ran.
fn read_throughout(load: &LoadRecord) -> bool {
    let (Some(first), Some(last)) = (load.samples.first(), load.samples.last()) else {
        return false;
    };
    let spaced = load.samples.windows(2).all(|pair| {
        pair[0].unix < pair[1].unix
            && pair[1].unix - pair[0].unix <= MAX_SAMPLE_GAP_SECONDS
            && pair[0].monotonic_ms < pair[1].monotonic_ms
    });
    let wall = (last.unix.saturating_sub(first.unix)).saturating_mul(1_000);
    let monotonic = last.monotonic_ms.saturating_sub(first.monotonic_ms);
    load.samples.len() >= 3
        && first.unix == load.started_unix
        && last.unix == load.stopped_unix
        && spaced
        && wall.abs_diff(monotonic) <= MAX_CLOCK_DISAGREEMENT_MS
        && load
            .samples
            .iter()
            .all(|sample| sample.workers.len() == load.processes.len())
}

/// Read throughout, and in every reading each worker could run only on its assigned CPU and had not lost CPU time; each
/// consumed some.
fn sampled(load: &LoadRecord) -> bool {
    read_throughout(load)
        && load.processes.iter().enumerate().all(|(index, worker)| {
            let readings = || load.samples.iter().filter_map(|s| s.workers.get(index));
            let ticks: Vec<u64> = readings().map(|reading| reading.cpu_ticks).collect();
            worker
                .assigned_cpu
                .is_some_and(|cpu| readings().all(|r| r.cpus_allowed == cpu.to_string()))
                && ticks.windows(2).all(|pair| pair[0] <= pair[1])
                && ticks.first() < ticks.last()
                && ticks.last() == Some(&worker.cpu_ticks)
        })
}

/// Every worker was pinned to a CPU the game could run on, still was when it was stopped, and consumed CPU time there:
/// processes that merely existed are no competition.
/// Every worker was in one and the same cgroup made for an owned load, directly under the one the campaign ran in.
fn in_own_cgroup(load: &LoadRecord) -> bool {
    use super::owned_load::load_cgroup::PREFIX;
    load.processes.first().is_some_and(|first| {
        first.cgroup.rsplit_once('/').is_some_and(|(parent, name)| {
            name.starts_with(PREFIX)
                && !load.parent_cgroup.is_empty()
                // The directory itself was identified by its kernel generation (device and inode), not only named.
                && load.cgroup_inode != 0
                && load.cgroup_device != 0
                // And it was made under a directory with a generation of its own, not itself.
                && load.parent_inode != 0
                && load.parent_device != 0
                && (load.parent_device, load.parent_inode) != (load.cgroup_device, load.cgroup_inode)
                && parent == load.parent_cgroup.trim_end_matches('/')
        }) && load.processes.iter().all(|w| w.cgroup == first.cgroup)
    })
}

/// Every worker is its own process: no pid or (pid, start) pair appears twice, so one process's readings are not counted
/// as several workers' work.
fn distinct_workers(load: &LoadRecord) -> bool {
    let pids: std::collections::BTreeSet<_> =
        load.processes.iter().map(|w| w.pid.as_u32()).collect();
    let pairs: std::collections::BTreeSet<_> = load
        .processes
        .iter()
        .map(|w| (w.pid.as_u32(), w.start_ticks))
        .collect();
    pids.len() == load.processes.len() && pairs.len() == load.processes.len()
}

fn placed(load: &LoadRecord) -> bool {
    let Ok(target) = crate::topology::parse_cpu_list(&load.target_cpus) else {
        return false;
    };
    load.processes.iter().all(|worker| {
        worker.assigned_cpu.is_some_and(|cpu| {
            target.contains(&cpu) && worker.cpus_allowed == cpu.to_string() && worker.cpu_ticks > 0
        })
    })
}

/// The receipt this evidence supports, derived and never asserted.
pub fn reconstruct(
    evidence: &PressureControlEvidence,
) -> Result<PressureControlReceipt, &'static str> {
    if evidence.schema != 1 {
        return Err("PressureControlSchemaUnsupported");
    }
    let load = &evidence.load;
    // The campaign started the load and it ended: a record that never ended, or whose workers were not all joined, is not
    // a load the campaign owned.
    let owned = load.workers > 0
        && load.started_unix < load.stopped_unix
        && load.all_joined
        && load.cleaned
        && load.pid.as_u32() != 0
        && load.start_ticks != 0
        // Every worker is a process of its own, identified, and not the campaign itself.
        && load.processes.len() == load.workers as usize
        && load
            .processes
            .iter()
            .all(|worker| worker.pid != load.pid && worker.pid.as_u32() != 0 && worker.start_ticks != 0)
        && distinct_workers(load)
        && placed(load)
        && sampled(load)
        && in_own_cgroup(load);
    // One population before the load, one inside it, each valid.
    let (baseline, loaded) = (&evidence.baseline, &evidence.loaded);
    if baseline.end_unix > load.started_unix
        || loaded.start_unix < load.started_unix
        || loaded.end_unix > load.stopped_unix
    {
        return Err("PressureWindowsNotOrderedAroundTheLoad");
    }
    let (baseline_events, baseline_p95) = read(baseline)?;
    let (loaded_events, loaded_p95) = read(loaded)?;
    // The action the controller applied: held inside the loaded window, and the worker shows that very transaction on that
    // very process prepared, applied and restored.
    let receipt = &evidence.action.receipt;
    let held = match (
        receipt["applied_unix"].as_u64(),
        receipt["settled_unix"].as_u64(),
    ) {
        (Some(applied), Some(settled)) => {
            applied < settled && applied >= loaded.start_unix && settled <= loaded.end_unix
        }
        _ => false,
    };
    let worker_shows_it = (|| {
        let process = AttemptProcess {
            slot: 0,
            pid: stutter_core::ids::Pid::new(u32::try_from(receipt["pid"].as_u64()?).ok()?),
            start_ticks: receipt["start_ticks"].as_u64()?,
            uid: u32::try_from(receipt["uid"].as_u64()?).ok()?,
            started_unix: loaded.start_unix,
            completed_unix: loaded.end_unix,
        };
        worker_provenance::verify(
            &serde_json::to_vec(&evidence.action.worker_transactions).ok()?,
            action_of(receipt)?,
            &evidence.boot_id,
            &Value::Array(vec![receipt.clone()]),
            &[process],
        )
        .ok()
    })()
    .is_some();
    // The restoration by the same rules every action receipt is held to (a witnessed thread exit is not a difference).
    let state_restored = action_of(receipt).is_some_and(|action| {
        receipt["uid"]
            .as_u64()
            .and_then(|uid| u32::try_from(uid).ok())
            .is_some_and(|uid| {
                crate::autotune::research::child_verify_rules::receipts_valid(
                    &Value::Array(vec![receipt.clone()]),
                    action,
                    uid,
                )
                .is_ok()
            })
    });
    Ok(PressureControlReceipt {
        schema: 1,
        binary_sha256: evidence.binary_sha256.clone(),
        captured_unix: evidence.captured_unix,
        load_owned_by_campaign: owned,
        // Each population has to carry the sample floor by itself: a large one cannot make up for a sparse one.
        scoped_events: baseline_events.min(loaded_events),
        baseline_runnable_p95_ms: baseline_p95,
        loaded_runnable_p95_ms: loaded_p95,
        action_applied: held && worker_shows_it,
        restored_independently: held && worker_shows_it && state_restored,
    })
}

#[cfg(test)]
#[path = "pressure_evidence_tests.rs"]
mod tests;

/// Whether the load's own record shows it competing: identified workers, each confined to its assigned CPU through
/// readings that cover the load, consuming CPU time, and all joined at the end.
pub(crate) fn competed(load: &LoadRecord) -> bool {
    load.workers > 0
        && load.all_joined
        && load.cleaned
        && load.processes.len() == load.workers as usize
        && sampled(load)
        && in_own_cgroup(load)
}

/// Whether the load's own record shows it writing: joined, read throughout, and the bytes it caused to be written grew.
pub(crate) fn wrote(load: &LoadRecord) -> bool {
    let written = |sample: Option<&super::owned_load::LoadSample>| {
        sample.map_or(0, |sample| {
            sample
                .workers
                .iter()
                .map(|reading| reading.write_bytes)
                .sum::<u64>()
        })
    };
    load.all_joined
        && load.cleaned
        && read_throughout(load)
        && in_own_cgroup(load)
        && written(load.samples.last()) > written(load.samples.first())
}

/// A load record of one worker on `cpu`, read through `[1_000, 1_300]`.
#[cfg(test)]
pub(crate) fn competing_load_for_tests(cpu: u32) -> LoadRecord {
    use super::owned_load::{LoadProcess, LoadReading, LoadSample};
    let samples = (1_000u64..=1_300)
        .step_by(20)
        .map(|unix| LoadSample {
            unix,
            monotonic_ms: unix * 1_000,
            workers: vec![LoadReading {
                cpu_ticks: (unix - 1_000) * 3,
                cpus_allowed: cpu.to_string(),
                write_bytes: (unix - 1_000) * 1_000,
            }],
        })
        .collect();
    LoadRecord {
        pid: stutter_core::ids::Pid::new(4_242),
        start_ticks: 99,
        uid: 1_000,
        workers: 1,
        processes: vec![LoadProcess {
            pid: stutter_core::ids::Pid::new(4_300),
            start_ticks: 100,
            cpus_allowed: cpu.to_string(),
            cgroup: "/app.slice/stutter-research-load-1".into(),
            assigned_cpu: Some(cpu),
            cpu_ticks: 900,
        }],
        target_cpus: "0-7".into(),
        parent_cgroup: "/app.slice".into(),
        cgroup_device: 1,
        cgroup_inode: 42,
        parent_device: 7,
        parent_inode: 8,
        started_unix: 1_000,
        stopped_unix: 1_300,
        all_joined: true,
        cleaned: true,
        samples,
    }
}
