//! The owned-pressure control inside the funnel (PLAN G5). During the loaded attempt of a pressure-control study the
//! campaign's own session is ticked with the study: a baseline stretch, then its bounded load, then stop and join. The
//! gate permits the action only while the load runs (`persistence::arm_gate_for`). Anything that ends the attempt early,
//! or a health stop, ends the session and its load; nothing is recorded for a session that did not finish. When the study
//! is sealed, the control's raw record is built from that attempt's own epochs, the gate's receipt and the worker's
//! export, refused unless it attests, and written once into the study's own directory.

use std::collections::BTreeMap;

use super::{
    super::{
        Treatment,
        child_study::{ChildStudy, Stage},
        child_verify_rules::processes_of,
        pressure_control::{
            owned_load::{MAX_SECONDS, placement},
            pressure_session::{Plan, PressureSession, Schedule, assemble, record},
        },
        report::AttemptEvidenceV1,
        report_store::{read_private, read_private_bounded},
        resident_observer::AttemptResident,
    },
    DriverStudyAttempts,
};

/// The stretch without load before it starts.
const BASELINE_SECONDS: u64 = 60;
/// The longest the load runs; the intent's own owned-pressure ceiling bounds it further.
const LOADED_SECONDS: u64 = 240;
/// How long before a load or a long route ends the campaign asks for kept actions to be released, so that the restore
/// falls inside them.
const SETTLE_LEAD_SECONDS: u64 = 45;

#[path = "driver_attempts_diagnosis.rs"]
mod diagnosis;
#[path = "driver_attempts_outside.rs"]
pub(crate) mod outside;
#[path = "driver_attempts_probe.rs"]
pub(crate) mod probe;

#[derive(Default)]
pub(super) struct PressureRun {
    pub(super) outside: outside::OutsideRun,
    /// The study and attempt the session belongs to.
    owner: Option<(String, u32)>,
    session: Option<PressureSession>,
    /// The finished session of a study, with the attempt it loaded.
    finished: Option<(String, u32, Schedule)>,
    /// The running attempt and when it was first seen.
    route: Option<(u32, u64)>,
    diagnosis: diagnosis::DiagnosisRun,
    bystander: Option<probe::Bystander>,
    /// Replaces the worker command.
    #[cfg(test)]
    pub(super) worker: Option<fn() -> std::process::Command>,
    /// Replaces the I/O worker command: it is given the file the worker must create and write.
    #[cfg(test)]
    pub(super) io_worker: Option<fn(&std::path::Path) -> std::process::Command>,
    /// Stands in for the game's allowed CPU list, where there is no game process.
    #[cfg(test)]
    pub(super) target_cpus: Option<String>,
    /// Stands in for whether the game's device is the writer's, where there is no game process to read it from.
    #[cfg(test)]
    pub(super) game_shares_device: Option<bool>,
}

/// The threads of a CPU's physical core as the kernel lists them (empty when unreadable).
pub(super) fn smt_siblings(cpu: u32) -> Vec<u32> {
    std::fs::read_to_string(format!(
        "/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
    ))
    .ok()
    .and_then(|list| crate::topology::parse_cpu_list(list.trim()).ok())
    .unwrap_or_default()
}

/// The load sized and placed for a game allowed on `target` (`Cpus_allowed_list`), or `None` when that cannot be read or
/// leaves nowhere to put a worker.
fn plan_of(owned_seconds: u32, target: String) -> Option<(Plan, (String, Vec<u32>))> {
    let allowed = crate::topology::parse_cpu_list(&target).ok()?;
    let machine = std::thread::available_parallelism().map_or(1, usize::from);
    let cpus = placement(&allowed, smt_siblings, machine);
    let plan = Plan {
        workers: cpus.len(),
        baseline_seconds: BASELINE_SECONDS,
        loaded_seconds: u64::from(owned_seconds)
            .min(LOADED_SECONDS)
            .min(MAX_SECONDS - 1),
    };
    (!cpus.is_empty()).then_some((plan, (target, cpus)))
}

/// The CPUs the kernel lets this process run on.
fn allowed_cpus(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .map(|list| list.trim().to_owned())
}

impl DriverStudyAttempts {
    /// End any running session: its load is killed and reaped by the drop, and it leaves no schedule.
    pub(super) fn stop_pressure(&mut self) {
        self.pressure.session = None;
        self.pressure.diagnosis = Default::default();
        // An interrupted attempt's outside work is stopped and not kept.
        self.pressure.outside.abandon();
        self.pressure.bystander = None;
    }

    /// Near the end of the control's load, or of a long action route, ask the runtime to release what it kept.
    pub(super) fn request_settlement(&mut self, study: &ChildStudy, now: u64, running: bool) {
        if study.stage.gated_action().is_none() || !running {
            return;
        }
        let load_ending = self
            .pressure
            .session
            .as_ref()
            .and_then(PressureSession::loaded_until)
            .is_some_and(|until| now + SETTLE_LEAD_SECONDS >= until);
        if let Some(attempt) = self.host.attempt_index()
            && self.pressure.route.map(|route| route.0) != Some(attempt)
        {
            self.pressure.route = Some((attempt, now));
        }
        let route_ending = self
            .pressure
            .route
            .zip(self.parent.long_work_unit.as_ref())
            .is_some_and(|((_, started), unit)| {
                now + SETTLE_LEAD_SECONDS >= started + u64::from(unit.duration_seconds)
            });
        if (load_ending || route_ending)
            && let Some(gate) = &self.gate
            && let Ok(mut gate) = gate.lock()
        {
            gate.request_release();
        }
    }

    pub(super) fn pressure_loading(&self) -> bool {
        self.pressure
            .session
            .as_ref()
            .is_some_and(PressureSession::loading)
    }

    /// Advance the control with the study at `now`; `running` is whether an attempt is running.
    pub(super) fn tick_pressure(&mut self, study: &ChildStudy, now: u64, running: bool) {
        self.stream_resident(study);
        self.tick_probe(study, now);
        self.tick_diagnosis(study, now, running);
        self.tick_outside_work(study, now, running);
        if !matches!(study.stage, Stage::PressureControl(_)) {
            return;
        }
        let attempt = (running
            && self.host.attempt_treatment() == Some(Treatment::On)
            && self.host.game_process().is_some())
        .then(|| self.host.attempt_index())
        .flatten();
        let Some(attempt) = attempt else {
            // Not the loaded attempt, or it is over: a running load is stopped and joined by the drop.
            self.pressure.session = None;
            return;
        };
        // Owned CPU pressure never starts, and a running one is stopped and joined, while the platform withholds it (A47-01).
        if self.host.cpu_pressure_withheld() {
            self.pressure.session = None;
            return;
        }
        let owner = (study.study_sha256.clone(), attempt);
        if self.pressure.owner.as_ref() != Some(&owner) {
            self.pressure.owner = Some(owner);
            let target = self
                .host
                .game_process()
                .and_then(|game| allowed_cpus(game.pid.as_u32()));
            #[cfg(test)]
            let target = self.pressure.target_cpus.clone().or(target);
            let session = target
                .and_then(|target| {
                    plan_of(self.parent.max_owned_pressure_seconds_per_study, target)
                })
                .ok_or("PressurePlacementUnknown")
                .and_then(|(plan, placement)| PressureSession::new(plan, placement));
            #[cfg(test)]
            let session = session.map(|session| match self.pressure.worker {
                Some(worker) => session.with_worker(Box::new(move |_, _| worker())),
                None => session,
            });
            self.pressure.session = session
                .inspect_err(|code| log::warn!("pressure control refused: {code}"))
                .ok();
        }
        let halted = self.host.health_blocked();
        let Some(session) = self.pressure.session.as_mut() else {
            return;
        };
        match session.tick(now, halted) {
            Ok(None) => {}
            Ok(Some(schedule)) => {
                self.pressure.finished = Some((study.study_sha256.clone(), attempt, schedule));
                self.pressure.session = None;
            }
            Err(code) => {
                log::warn!("pressure control ended without a record: {code}");
                self.pressure.session = None;
            }
        }
        let workers = self
            .pressure
            .session
            .as_ref()
            .map_or_else(Vec::new, PressureSession::load_workers);
        if let Some((resident, _)) = &self.resident
            && let Ok(mut observer) = resident.lock()
        {
            observer.watch_load(workers);
        }
    }

    /// A pressure control's stage evidence is the action evidence and the sealed control record together; any other
    /// study keeps its own.
    pub(super) fn with_pressure_control(
        &self,
        study: &ChildStudy,
        checked: Option<bool>,
        study_dir: &std::fs::File,
        windows: &[AttemptResident],
        evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    ) -> Option<bool> {
        self.seal_probe(study, study_dir, evidence);
        if matches!(study.stage, Stage::Diagnosis(_)) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs());
            return Some(self.seal_diagnosis(study, study_dir, evidence, now));
        }
        if !matches!(study.stage, Stage::PressureControl(_)) {
            return checked;
        }
        Some(
            checked == Some(true)
                && self.seal_pressure_control(study, study_dir, windows, evidence),
        )
    }

    /// Build and write the control's record. `false` when the session did not finish or its record does not attest.
    fn seal_pressure_control(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
        windows: &[AttemptResident],
        evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    ) -> bool {
        let sealed = || -> Result<(), String> {
            let (owner, attempt, schedule) = self
                .pressure
                .finished
                .as_ref()
                .ok_or("PressureSessionUnfinished")?;
            if owner != &study.study_sha256 {
                return Err("PressureSessionOfAnotherStudy".into());
            }
            let process = processes_of(evidence)
                .into_iter()
                .find(|process| process.slot == *attempt)
                .ok_or("PressureAttemptIncomplete")?;
            let (index, _window) = windows
                .iter()
                .enumerate()
                .find(|(_, window)| {
                    window.attempt == Some(*attempt)
                        && window.target.pid == process.pid
                        && window.target.start_ticks == process.start_ticks
                        && !window.epochs_truncated
                        && window.lost_events == 0
                        && window.invalid_intervals == 0
                        && !window.target_changed
                })
                .ok_or("PressureAttemptUnobserved")?;
            let uid = self.parent.uid;
            // The window's epochs come from its chunk, the one window at a time.
            let (_, epochs) = super::stream::load_window(study_dir, uid, index)
                .ok_or("PressureAttemptUnobserved")?;
            let receipts: Vec<serde_json::Value> =
                read_private(study_dir, "action-receipts.json", uid)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .ok_or("PressureReceiptsMissing")?;
            let worker: Vec<serde_json::Value> = read_private_bounded(
                study_dir,
                super::super::worker_provenance::FILE,
                uid,
                super::super::controller_provenance::MAX_BYTES,
            )
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or("PressureWorkerExportMissing")?;
            let binary =
                super::super::deploy_receipt::own_binary_sha256().ok_or("PressureBinaryUnknown")?;
            let campaign = self.parent.digest().map_err(|error| error.to_string())?;
            let built = assemble(
                schedule,
                &epochs,
                &receipts,
                worker,
                (&campaign, &self.parent.boot_id),
                &binary,
                // The record's contents were fixed when the load ended.
                schedule.loaded.1,
            )?;
            record(study_dir, &built).map_err(|error| error.to_string())
        }();
        sealed
            .inspect_err(|code| log::warn!("pressure control not sealed: {code}"))
            .is_ok()
    }
}

#[cfg(test)]
impl PressureRun {
    pub(super) fn diagnosis_loading(&self) -> bool {
        self.diagnosis.loading()
    }
}

#[cfg(test)]
#[path = "driver_attempts_pressure_tests.rs"]
mod tests;
