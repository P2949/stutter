//! The orchestration of an owned-pressure control, advanced one tick at a time so the controller that applies and
//! restores the action under it is never blocked. The session first lets a baseline stretch pass with no load, then
//! starts the campaign's own bounded load, and after the loaded stretch stops and joins it, leaving the `Schedule`:
//! when each stretch ran and the load's own record. Nothing is measured here. The populations are cut from the resident
//! observer's per-interval record of the same game process (`assemble`), the very record the action studies use, and the
//! action is whatever the controller itself did under the load.
//!
//! A halt stops the session at once. A load that is running when the session fails, halts or is dropped is killed and
//! reaped (`OwnedLoad` stops on drop), and a session that did not finish leaves no schedule.

use std::process::Command;

use serde_json::Value;

use super::{
    attested,
    owned_load::{LoadRecord, MAX_SECONDS, OwnedLoad},
    pressure_evidence::{ActionRecord, Population, PressureControlEvidence, reconstruct},
};
use crate::autotune::research::action_epochs::{Epoch, population};

/// The size of one control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub workers: usize,
    /// How long the stretch without load is.
    pub baseline_seconds: u64,
    /// How long the load runs; the action has to be applied and restored inside it.
    pub loaded_seconds: u64,
}

/// What a finished session did, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub baseline: (u64, u64),
    pub loaded: (u64, u64),
    pub load: LoadRecord,
}

enum State {
    Idle,
    Baseline {
        from: u64,
    },
    Loaded {
        baseline: (u64, u64),
        /// When the load started, by the monotonic clock.
        since: u64,
        load: Box<OwnedLoad>,
    },
    Over,
}

type Worker = Box<dyn Fn(u64, u32) -> Command + Send>;
/// The campaign's monotonic clock in milliseconds. It is given the wall second only so that a test can derive from it.
type Monotonic = Box<dyn Fn(u64) -> u64 + Send>;

pub struct PressureSession {
    plan: Plan,
    /// `None`: this program's own load-worker command.
    worker: Option<Worker>,
    /// The game's allowed CPU list and the CPU of it each worker is pinned to.
    placement: (String, Vec<u32>),
    state: State,
    monotonic: Monotonic,
    last: u64,
}

impl PressureSession {
    pub fn new(plan: Plan, placement: (String, Vec<u32>)) -> Result<Self, &'static str> {
        // The workers' own deadline must outlast the loaded stretch, so it is bounded below their ceiling.
        if plan.baseline_seconds == 0
            || plan.loaded_seconds == 0
            || plan.loaded_seconds >= MAX_SECONDS
        {
            return Err("OwnedLoadDurationRefused");
        }
        Ok(Self {
            plan,
            worker: None,
            placement,
            state: State::Idle,
            monotonic: {
                let origin = std::time::Instant::now();
                Box::new(move |_| u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX))
            },
            last: 0,
        })
    }

    /// Replace the worker command. A test's wall seconds are synthetic, so its monotonic clock follows them.
    #[cfg(test)]
    pub fn with_worker(mut self, worker: Worker) -> Self {
        self.worker = Some(worker);
        self.monotonic = Box::new(|now| now * 1_000);
        self
    }

    /// When the running load is due to stop.
    pub fn loaded_until(&self) -> Option<u64> {
        match &self.state {
            State::Loaded { baseline, .. } => Some(baseline.1 + self.plan.loaded_seconds),
            _ => None,
        }
    }

    /// The running load's workers: pid and start time.
    pub fn load_workers(&self) -> Vec<(u32, u64)> {
        match &self.state {
            State::Loaded { load, .. } => load.workers(),
            _ => Vec::new(),
        }
    }

    /// Whether the load is running now.
    pub fn loading(&self) -> bool {
        matches!(self.state, State::Loaded { .. })
    }

    /// Advance to `now` (unix seconds). `Ok(Some)` once, when the loaded stretch has ended and the load is joined; an
    /// error ends the session, and any later tick says it is over.
    pub fn tick(&mut self, now: u64, halted: bool) -> Result<Option<Schedule>, &'static str> {
        // Taking the state means every early return drops, and so stops, a running load.
        let state = std::mem::replace(&mut self.state, State::Over);
        if matches!(state, State::Over) {
            return Err("PressureSessionOver");
        }
        if halted {
            return Err("PressureControlHalted");
        }
        if now < self.last {
            return Err("PressureClockWentBack");
        }
        self.last = now;
        match state {
            State::Idle => self.state = State::Baseline { from: now },
            State::Baseline { from } if now - from >= self.plan.baseline_seconds => {
                let mut load = self.start(now)?;
                let since = (self.monotonic)(now);
                load.sample(now, since);
                self.state = State::Loaded {
                    baseline: (from, now),
                    since,
                    load: Box::new(load),
                };
            }
            State::Loaded {
                baseline,
                since,
                mut load,
            } => {
                let from = baseline.1;
                // A worker that ended early means the stretch was not loaded as planned.
                if load.alive() != self.plan.workers {
                    return Err("PressureLoadEndedEarly");
                }
                let monotonic = (self.monotonic)(now);
                load.sample(now, monotonic);
                // The deadline is monotonic; a wall clock that disagreed with it fails the record's own check.
                if monotonic.saturating_sub(since) >= self.plan.loaded_seconds * 1_000 {
                    let load = load.stop(now);
                    return Ok(Some(Schedule {
                        baseline,
                        loaded: (from, now),
                        load,
                    }));
                }
                self.state = State::Loaded {
                    baseline,
                    since,
                    load,
                };
            }
            other => self.state = other,
        }
        Ok(None)
    }

    fn start(&self, now: u64) -> Result<OwnedLoad, &'static str> {
        // The workers stop by themselves even if no later tick ever comes.
        let mut load = match &self.worker {
            Some(worker) => OwnedLoad::start_with(self.plan.workers, MAX_SECONDS, now, worker),
            None => OwnedLoad::start(self.plan.workers, MAX_SECONDS, now),
        }?;
        let (target, cpus) = &self.placement;
        load.place(target, cpus)?;
        Ok(load)
    }
}

/// The target game's population over one stretch, cut from its per-interval record.
fn cut(epochs: &[Epoch], (from, to): (u64, u64)) -> Result<Population, &'static str> {
    let (histogram, max_ns, _) = population(epochs, from, to).ok_or("PressurePopulationInvalid")?;
    Ok(Population {
        start_unix: from,
        end_unix: to,
        histogram,
        max_ns,
    })
}

/// The raw record of a finished session: the two populations of the game's own intervals, the controller's receipt of
/// the action it held inside the loaded stretch and the worker's export. Refused unless the record attests: a control
/// without an action, a restoration, enough events or visible pressure is not a control.
pub fn assemble(
    schedule: &Schedule,
    epochs: &[Epoch],
    receipts: &[Value],
    worker_transactions: Vec<Value>,
    (campaign_sha256, boot_id): (&str, &str),
    binary_sha256: &str,
    now: u64,
) -> Result<PressureControlEvidence, &'static str> {
    let receipt = receipts
        .iter()
        .find(|receipt| {
            receipt["applied_unix"]
                .as_u64()
                .is_some_and(|at| at >= schedule.loaded.0)
                && receipt["settled_unix"]
                    .as_u64()
                    .is_some_and(|at| at <= schedule.loaded.1)
        })
        .ok_or("PressureControlActionNotApplied")?;
    let evidence = PressureControlEvidence {
        schema: 1,
        campaign_sha256: campaign_sha256.to_owned(),
        binary_sha256: binary_sha256.to_owned(),
        boot_id: boot_id.to_owned(),
        captured_unix: now,
        load: schedule.load.clone(),
        baseline: cut(epochs, schedule.baseline)?,
        loaded: cut(epochs, schedule.loaded)?,
        action: ActionRecord {
            receipt: receipt.clone(),
            worker_transactions,
        },
    };
    let derived = reconstruct(&evidence)?;
    attested(&derived, binary_sha256, now)?;
    Ok(evidence)
}

/// Write the finished control's raw record into its study directory (never over an existing one).
pub fn record(dir: &std::fs::File, evidence: &PressureControlEvidence) -> anyhow::Result<()> {
    crate::autotune::research::report_store::write_new(
        dir,
        super::pressure_evidence::EVIDENCE_FILE,
        &serde_json::to_vec_pretty(evidence)?,
    )
}

#[cfg(test)]
#[path = "pressure_session_tests.rs"]
mod tests;
