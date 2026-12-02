//! The diagnosis cases of PLAN P6 as the campaign can produce them: what each case injects, whether the attempt really
//! had that condition (judged from the load's own record and the attempt's raw events), and what the live controller
//! reported in it. The truth is a property of the case, fixed before any attempt runs; nothing here chooses it from
//! what was observed. A case whose condition did not hold produces no diagnosis row.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

#[path = "compile_load.rs"]
pub mod compile_load;
#[path = "diagnosis_condition.rs"]
mod condition;
pub use condition::Measured;

use super::{DiagnosisRow, TruthRow, name_of, oracle_causes};
use crate::autotune::research::{
    oracle::Cause,
    pressure_control::{owned_load::LoadRecord, pressure_evidence},
    resident_observer::guard_events::GuardEvent,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosisCase {
    /// The game with nothing added: the matched negative control.
    CleanIdle,
    /// Owned CPU contenders pinned to CPUs the game runs on.
    Contention,
    /// The same contenders on CPUs the game may not use.
    Separated,
    /// The game saturating its GPU, with nothing added.
    GpuSaturated,
    /// An owned writer competing for storage (PLAN P6's non-destructive I/O competition).
    BlockIo,
    /// An owned fixed-work compile pinned to CPUs the game runs on (PLAN D3), planned only with a named compiler.
    Compile,
}

/// The fewest GPU samples that may show how busy the GPU was.
const MIN_GPU_SAMPLES: usize = 30;

/// Every case every diagnosis campaign plans, in order; `Compile` (D3) is added when the intent names a compiler. D2 is
/// always planned and, on a host where the game leaves no physical core outside its own, blocked with that reason.
pub const CASES: [DiagnosisCase; 5] = [
    DiagnosisCase::CleanIdle,
    DiagnosisCase::Contention,
    DiagnosisCase::Separated,
    DiagnosisCase::GpuSaturated,
    DiagnosisCase::BlockIo,
];

impl DiagnosisCase {
    pub fn id(self) -> &'static str {
        match self {
            Self::CleanIdle => "D0",
            Self::Contention => "D1",
            Self::Separated => "D2",
            Self::GpuSaturated => "D5",
            Self::BlockIo => "P6-IO",
            Self::Compile => "D3",
        }
    }

    /// The injected cause, `None` for a negative control.
    pub fn truth(self) -> Option<Cause> {
        match self {
            Self::CleanIdle | Self::Separated => None,
            // A compile pinned to the game's CPUs competes for them as the contenders do.
            Self::Contention | Self::Compile => Some(Cause::RunnableDelay),
            Self::GpuSaturated => Some(Cause::GpuBound),
            Self::BlockIo => Some(Cause::IoPressure),
        }
    }

    pub fn truth_row(self) -> TruthRow {
        TruthRow {
            case_id: self.id().to_owned(),
            injected: self.truth().map(|cause| name_of(cause).to_owned()),
        }
    }

    /// Whether the campaign starts a load of its own for this case.
    pub fn loads(self) -> bool {
        matches!(
            self,
            Self::Contention | Self::Separated | Self::BlockIo | Self::Compile
        )
    }
}

/// What the campaign did in a case's attempt: the CPUs the game could run on and the load it ran, if any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseSetup {
    /// The treated attempt that had the condition.
    pub attempt: u32,
    pub game_cpus: String,
    pub load: Option<LoadRecord>,
    /// The compiles a compile case's workers finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_units: Option<u64>,
    /// For the I/O case: whether the writer's file and the game's own directory are on one filesystem device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_device: Option<bool>,
    /// Why the case could not be set up on this host, when the host itself rules it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// The raw CPU topology a blocked separated case was ruled out from, so the ruling can be recomputed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology: Option<CaseTopology>,
}

/// The online CPUs and the thread groups of their physical cores, as lists, read when a case was ruled out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseTopology {
    pub online: String,
    pub cores: Vec<String>,
}

impl CaseSetup {
    /// Whether the host really leaves the game no physical core of its own to separate onto: the game uses some CPU, and every
    /// online CPU shares a core with a thread the game may use or has no readable core. Recomputed from the raw topology.
    pub fn leaves_no_separate_core(&self) -> bool {
        let parse = |list: &str| crate::topology::parse_cpu_list(list).ok();
        let (Some(topology), Some(game)) = (self.topology.as_ref(), parse(&self.game_cpus)) else {
            return false;
        };
        let Some(online) = parse(&topology.online) else {
            return false;
        };
        let cores: Option<Vec<Vec<u32>>> = topology.cores.iter().map(|list| parse(list)).collect();
        let Some(cores) = cores else {
            return false;
        };
        !game.is_empty()
            && !online.is_empty()
            && online.iter().all(|cpu| {
                cores
                    .iter()
                    .find(|core| core.contains(cpu))
                    .is_none_or(|core| core.iter().any(|thread| game.contains(thread)))
            })
    }
}

/// What the runtime saw of the attempt: its raw events, bounds and the planner's own account.
pub struct CaseWindow<'a> {
    pub events: &'a [GuardEvent],
    /// The target game's runnable-delay population over the attempt.
    pub histogram: &'a [crate::metrics::LatencyHistogramBucket],
    pub max_ns: u64,
    pub started_unix: u64,
    pub ended_unix: u64,
    pub lost_events: u64,
    pub truncated: bool,
    pub evaluations: u64,
    /// Planning passes that offered an authorized action.
    pub candidates: u64,
}

fn median_gpu_busy(events: &[GuardEvent]) -> Option<u32> {
    let mut busy: Vec<u32> = events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Gpu { sample, .. } => sample.gpu_busy_percent,
            _ => None,
        })
        .collect();
    if busy.len() < MIN_GPU_SAMPLES {
        return None;
    }
    busy.sort_unstable();
    Some(busy[busy.len() / 2])
}

/// The load competed through most of the attempt on CPUs that are (`shared`) or are not the game's.
fn load_held(setup: &CaseSetup, window: &CaseWindow<'_>, shared: bool) -> Result<(), &'static str> {
    let load = setup.load.as_ref().ok_or("DiagnosisLoadMissing")?;
    if !pressure_evidence::competed(load) {
        return Err("DiagnosisLoadDidNotCompete");
    }
    let game: BTreeSet<u32> = crate::topology::parse_cpu_list(&setup.game_cpus)
        .map_err(|_| "DiagnosisGameCpusUnknown")?
        .into_iter()
        .collect();
    let placed = load.processes.iter().all(|worker| {
        worker
            .assigned_cpu
            .is_some_and(|cpu| game.contains(&cpu) == shared)
    });
    if game.is_empty() || !placed {
        return Err("DiagnosisLoadOnTheWrongCpus");
    }
    through_most_of(load, window)
}

/// The load ran through at least half of the attempt.
fn through_most_of(load: &LoadRecord, window: &CaseWindow<'_>) -> Result<(), &'static str> {
    let ran = load.stopped_unix.min(window.ended_unix);
    let covered = ran.saturating_sub(load.started_unix.max(window.started_unix));
    let attempt = window.ended_unix.saturating_sub(window.started_unix);
    if covered.saturating_mul(2) < attempt {
        return Err("DiagnosisLoadMissedMostOfTheAttempt");
    }
    Ok(())
}

/// Whether the attempt had the case's condition.
pub fn condition_held(
    case: DiagnosisCase,
    setup: &CaseSetup,
    window: &CaseWindow<'_>,
) -> Result<(), &'static str> {
    if window.truncated || window.lost_events != 0 {
        return Err("DiagnosisWindowIncomplete");
    }
    // Silence from a planner that never looked is not an abstention.
    if window.evaluations == 0 {
        return Err("DiagnosisPlannerDidNotEvaluate");
    }
    if !case.loads() && setup.load.is_some() {
        return Err("DiagnosisUnplannedLoad");
    }
    match case {
        DiagnosisCase::CleanIdle => Ok(()),
        DiagnosisCase::Contention => load_held(setup, window, true),
        DiagnosisCase::Compile => {
            // A compiler that never finished a unit did not do the case's work.
            if setup.compile_units.is_none_or(|units| units == 0) {
                return Err("DiagnosisCompileFinishedNothing");
            }
            load_held(setup, window, true)
        }
        DiagnosisCase::Separated => load_held(setup, window, false),
        DiagnosisCase::BlockIo => {
            let load = setup.load.as_ref().ok_or("DiagnosisLoadMissing")?;
            if !pressure_evidence::wrote(load) {
                return Err("DiagnosisLoadDidNotCompete");
            }
            through_most_of(load, window)
        }
        // Judged from the measured windows alone.
        DiagnosisCase::GpuSaturated => Ok(()),
    }
}

/// The controller's row for a case whose matched attempts showed its condition, from every diagnosis it reported during
/// the treated attempt (`window`).
pub fn row(
    case: DiagnosisCase,
    setup: &CaseSetup,
    untreated: &CaseWindow<'_>,
    window: &CaseWindow<'_>,
) -> Result<DiagnosisRow, &'static str> {
    if setup.blocked.is_some() {
        return Err("DiagnosisBlockedByTheHost");
    }
    condition_held(case, setup, window)?;
    condition::contrast(case, setup, &Measured::of(untreated), &Measured::of(window))?;
    let attributed: Vec<_> = window
        .events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Diagnosis { causes, .. } => Some(causes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let reported: Vec<String> = oracle_causes(&attributed)
        .into_iter()
        .map(|cause| name_of(cause).to_owned())
        .collect();
    let unmapped: std::collections::BTreeSet<String> = attributed
        .iter()
        .filter(|cause| oracle_causes(std::slice::from_ref(*cause)).is_empty())
        .map(|cause| format!("{cause:?}"))
        .collect();
    let action_proposed = window.candidates > 0;
    Ok(DiagnosisRow {
        case_id: case.id().to_owned(),
        captured_unix: window.ended_unix,
        abstained: reported.is_empty() && !action_proposed,
        reported,
        action_proposed,
        unmapped: unmapped.into_iter().collect(),
    })
}

#[cfg(test)]
#[path = "diagnosis_case_tests.rs"]
mod tests;
