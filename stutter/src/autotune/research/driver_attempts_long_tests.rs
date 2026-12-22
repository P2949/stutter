//! A CP-LONG action study run through the real `DriverStudyAttempts` over the long host: the attempt is a
//! sealed session record instead of a native benchmark result, the study qualifies on the gate's proven
//! restoration, and independent verification replays the session record against the intent's unit.

use super::*;
use crate::autotune::research::{
    ResearchAction,
    action_child::ChildTarget,
    action_gate::{ActionGate, Holding, KernelState},
    child_study::{Stage, StudyResult, plan},
    long_host::LongAttemptHost,
    long_receipt::{LongProgress, LongSessionDriver, LongSessionRecord, Phase, SessionProcess},
    long_session::LongWorkUnit,
    study_executor::judge,
};

fn game() -> ChildTarget {
    ChildTarget {
        pid: stutter_core::ids::Pid::new(4242),
        start_ticks: 99,
        uid: crate::syscall::geteuid(),
    }
}

fn unit() -> LongWorkUnit {
    let route = [("loading", 120), ("travel", 600), ("combat", 480)].map(|(phase, seconds)| {
        crate::autotune::research::route_driver::RouteStep {
            phase: phase.into(),
            seconds,
        }
    });
    let names = route
        .iter()
        .map(|step| step.phase.clone())
        .collect::<Vec<_>>();
    let script_sha256 =
        crate::autotune::research::long_receipt::fixture_input_for(&names).script_sha256;
    let base_definition =
        crate::autotune::research::route_driver::definition_sha256_of(&route, &script_sha256);
    let helper_sha256 = "e".repeat(64);
    LongWorkUnit {
        id: "save-a-route-1".into(),
        duration_seconds: 1200,
        definition_sha256: stutter_core::hash::sha256_hex(
            format!("stutter-long-helper-v1\nbase:{base_definition}\nhelper:{helper_sha256}\n")
                .as_bytes(),
        ),
        route_sha256: crate::autotune::research::route_driver::schedule_sha256_of(&route),
        script_sha256,
        helper_sha256: Some(helper_sha256),
        destination_sha256: None,
        scene: None,
    }
}

/// What a test does on each action in place of the hand-written archives.
type ActHook = Option<Box<dyn FnMut(ChildTarget, u64)>>;

thread_local! {
    /// When set, what the controller and the worker do on each action replaces the hand-written archives (a test then
    /// lets the runtime's own archivers produce them): called with the process acted on and the second it was acted at.
    static ON_ACT: std::cell::RefCell<ActHook> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// Whether every session sits at the same fixed interval (then each attempt's action is shown at its own second
    /// inside it, so no two receipts share a window); a route that keeps its own clock sets this false.
    static FIXED_SESSIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

thread_local! {
    /// The unix second the controller is shown applying the action at: inside every session's window (a route
    /// that keeps its own clock advances it).
    static ACTED_AT: std::cell::Cell<u64> = const { std::cell::Cell::new(5_100) };
}

thread_local! {
    /// Simulated monotonic elapsed used by composed route fixtures, independent of controller wall-clock fixtures.
    static ATTEMPT_MONOTONIC_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The first fixture game PID. Above the kernel's highest possible PID, so that the observer's `/proc` identity check
/// cannot meet a real process that happens to hold a fixture's number.
const FIXTURE_PID: u32 = 4_200_000;

thread_local! {
    /// Real processes standing in for the attempts' games, for a test that lets the production runtime act on them.
    static STAND_INS: std::cell::RefCell<Vec<ChildTarget>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The game process of the Nth attempt: every launch is a new process.
fn attempt_process(slot: u32) -> ChildTarget {
    if let Some(real) = STAND_INS.with(|stand_ins| stand_ins.borrow().get(slot as usize).copied()) {
        return real;
    }
    ChildTarget {
        pid: stutter_core::ids::Pid::new(FIXTURE_PID + slot),
        start_ticks: 100 + u64::from(slot),
        uid: crate::syscall::geteuid(),
    }
}

thread_local! {
    /// What the test needs of the one study it runs: the process the host last attested and the worker tokens the
    /// gate's probe reads.
    static RIG: std::cell::RefCell<Option<(Sighted, std::sync::Arc<std::sync::atomic::AtomicU32>, std::path::PathBuf)>> =
        const { std::cell::RefCell::new(None) };
}

type Sighted = std::sync::Arc<std::sync::Mutex<Option<SessionProcess>>>;

/// Records the process the host attested to the route, and delegates everything else.
struct Observing<D>(D, Sighted);

impl<D: LongSessionDriver> LongSessionDriver for Observing<D> {
    fn observe_process(&mut self, process: Option<SessionProcess>) {
        *self.1.lock().unwrap() = process;
        self.0.observe_process(process);
    }
    fn observe_attempt_elapsed_ms(&mut self, elapsed_ms: Option<u64>) {
        self.0.observe_attempt_elapsed_ms(elapsed_ms);
    }
    fn check(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str> {
        self.0.check(unit)
    }
    fn start(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str> {
        self.0.start(unit)
    }
    fn poll(&mut self) -> LongProgress {
        self.0.poll()
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        self.0.abort()
    }
}

/// Plays the route to completion on the second poll of every session, as the unit says it must, as whichever
/// game process the host sighted for that attempt.
struct Route {
    definition: String,
    sighted: Option<SessionProcess>,
    polls: u32,
    attempt_origin_ms: Option<u64>,
}

impl LongSessionDriver for Route {
    fn check(
        &mut self,
        _: &crate::autotune::research::long_session::LongWorkUnit,
    ) -> Result<(), &'static str> {
        Ok(())
    }
    fn observe_process(&mut self, process: Option<SessionProcess>) {
        self.sighted = process;
    }
    fn start(&mut self, _: &LongWorkUnit) -> Result<(), &'static str> {
        self.polls = 0;
        Ok(())
    }
    fn poll(&mut self) -> LongProgress {
        self.polls += 1;
        if self.polls < 2 {
            self.attempt_origin_ms = Some(ATTEMPT_MONOTONIC_MS.get());
            return LongProgress::Running;
        }
        // The synthetic 20-minute route is expressed on the host's attempt clock.
        ATTEMPT_MONOTONIC_MS.with(|elapsed| {
            elapsed.set(self.attempt_origin_ms.unwrap_or(elapsed.get()) + 1_200_000)
        });
        // The record names the process the host sighted on this very attempt.
        let mut record = session(&self.definition);
        if let Some(process) = self.sighted {
            record.process = process;
        }
        LongProgress::Completed(Box::new(record))
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

fn session(definition: &str) -> LongSessionRecord {
    let mut record = LongSessionRecord {
        unit_id: "save-a-route-1".into(),
        definition_sha256: definition.into(),
        started_unix: 5_000,
        ended_unix: 5_000 + 1200,
        measurement_started_ms: 0,
        measurement_ended_ms: 1_200_000,
        settlement_started_ms: Some(1_200_000),
        settled_at_ms: Some(1_200_000),
        process: SessionProcess {
            pid: game().pid,
            start_ticks: game().start_ticks,
            uid: game().uid,
        },
        phases: vec![
            Phase {
                name: "loading".into(),
                started_unix: 5_000,
                ended_unix: 5_120,
                observed_ms: [0, 120_000],
            },
            Phase {
                name: "travel".into(),
                started_unix: 5_120,
                ended_unix: 5_720,
                observed_ms: [120_000, 720_000],
            },
            Phase {
                name: "combat".into(),
                started_unix: 5_720,
                ended_unix: 6_200,
                observed_ms: [720_000, 1_200_000],
            },
        ],
        max_poll_gap_seconds: Some(1),
        input: Some(crate::autotune::research::long_receipt::fixture_input(3)),
        settled: true,
        runtime: None,
        scene: None,
    };
    record.input.as_mut().unwrap().acknowledged_at_ms = record
        .phases
        .iter()
        .map(|phase| phase.observed_ms[0] + 1_000)
        .collect();
    record
}

type Shared = crate::autotune::research::action_gate::SharedActionGate;

thread_local! {
    /// How many times the gate has read its clock since the attempt's action began.
    static GATE_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn build(
    definition: &str,
) -> (
    tempfile::TempDir,
    DriverStudyAttempts,
    ChildStudy,
    Shared,
    ResearchIntentV1,
) {
    build_with(Route {
        definition: definition.to_owned(),
        sighted: None,
        polls: 0,
        attempt_origin_ms: None,
    })
}

fn build_with<D: LongSessionDriver + Send + 'static>(
    driver: D,
) -> (
    tempfile::TempDir,
    DriverStudyAttempts,
    ChildStudy,
    Shared,
    ResearchIntentV1,
) {
    build_with_clock(driver, None)
}

fn build_with_clock<D: LongSessionDriver + Send + 'static>(
    driver: D,
    monotonic_clock: Option<Box<dyn FnMut() -> Option<u64> + Send>>,
) -> (
    tempfile::TempDir,
    DriverStudyAttempts,
    ChildStudy,
    Shared,
    ResearchIntentV1,
) {
    ATTEMPT_MONOTONIC_MS.set(0);
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut parent = parent();
    parent.actions = vec![ResearchAction::CpuAffinityProfile];
    parent.max_active_seconds = 3600;
    parent.max_evidence_bytes = 1024 * 1024;
    // The sessions sit at unix 5000 and later, as twenty-minute routes do.
    parent.issued_unix_seconds = 4_000;
    parent.deadline_unix_seconds = 4_000 + 40_000;
    parent.long_attempt_seconds = Some(1800);
    parent.long_work_unit = Some(unit());
    parent.validate().unwrap();
    let study = plan(&parent)
        .unwrap()
        .into_iter()
        .find(|s| matches!(s.stage, Stage::Action(_)))
        .unwrap();
    let tokens = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    ACTED_AT.set(5_100);
    let held = tokens.clone();
    let kernel_effect = tokens.clone();
    let gate: Shared = std::sync::Arc::new(std::sync::Mutex::new(
        ActionGate::unarmed(Box::new(move || {
            Some(held.load(std::sync::atomic::Ordering::SeqCst))
        }))
        // The first read is when the action is shown held, the next when its restoration is accepted: 300 s later, as a
        // route that holds it for minutes would show.
        .with_clock(Box::new(|| {
            ACTED_AT.get()
                + 1
                + 300
                    * GATE_READS.with(|reads| {
                        let n = reads.get();
                        reads.set(n + 1);
                        n.min(1)
                    })
        }))
        .with_clock_bracket_sampler(Box::new(|| {
            Some(clock_fixtures::action_gate_bracket(ACTED_AT.get(), 300))
        }))
        .with_state_probe(Box::new(move |pid, known| {
            if STAND_INS.with(|stand_ins| !stand_ins.borrow().is_empty()) {
                return crate::autotune::research::action_gate::procfs_state_with_known_processes(
                    pid, known,
                );
            }
            let cpus = if kernel_effect.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                "0-15"
            } else {
                "2-3"
            };
            Some(KernelState {
                root_pid: Some(pid),
                cpus_allowed: cpus.into(),
                cgroup: "0::/app.slice".into(),
                tasks: [(pid, cpus.to_owned())].into(),
                processes: [(
                    pid,
                    crate::autotune::research::action_gate::ProcessKernelState {
                        parent_pid: 1,
                        start_ticks: u64::from(pid - FIXTURE_PID) + 100,
                        uid: crate::syscall::geteuid(),
                        cgroup: "0::/app.slice".into(),
                    },
                )]
                .into(),
                identity: Some((
                    u64::from(pid - FIXTURE_PID) + 100,
                    crate::syscall::geteuid(),
                )),
            })
        })),
    ));
    // Every attempt is its own game process, and the host follows the study's own schedule.
    let sighted = std::sync::Arc::new(std::sync::Mutex::new(None));
    let driver = Observing(driver, sighted.clone());
    let mut inner = Host::finishing();
    inner.processes = (0..64).map(attempt_process).collect();
    inner.schedule_out = Some(Default::default());
    let host = LongAttemptHost::new(inner, driver).with_monotonic_clock(
        monotonic_clock.unwrap_or_else(|| Box::new(|| Some(ATTEMPT_MONOTONIC_MS.get()))),
    );
    RIG.with(|rig| {
        *rig.borrow_mut() = Some((
            sighted,
            tokens,
            root.path().join("studies").join(&study.study_sha256[..16]),
        ))
    });
    // The controller's clock reads inside the sessions' interval, as a real one does while a route runs.
    let base = 5_101;
    let mut calls = 0u64;
    let attempts = DriverStudyAttempts::new(
        File::open(root.path()).unwrap(),
        parent.clone(),
        Box::new(host),
        // A real route is polled every two seconds for twenty minutes, so the controller's own clock is read
        // far more often than once per second of the study; it advances one second per 8 reads here.
        Box::new(move || {
            calls += 1;
            base + calls / 8
        }),
        Box::new(|| Ok(())),
        Box::new(|_| std::path::PathBuf::from("/nonexistent")),
        Box::new(|study| Ok(inputs_for(study))),
    )
    .with_action_gate(gate.clone());
    (root, attempts, study, gate, parent)
}

/// Runs the study to its end while the normal controller applies the action once in every attempt the host sights
/// (the gate refuses the ones the schedule leaves untreated) and restores it, as the gate observes.
fn run_acting(
    runner: &mut DriverStudyAttempts,
    study: &ChildStudy,
    gate: &Shared,
) -> AttemptsOutcome {
    try_run_acting(runner, study, gate).unwrap()
}

/// As `run_acting`, returning the first error of a poll.
fn try_run_acting(
    runner: &mut DriverStudyAttempts,
    study: &ChildStudy,
    gate: &Shared,
) -> anyhow::Result<AttemptsOutcome> {
    let (sighted, tokens, study_dir) = RIG.with(|rig| rig.borrow().clone().expect("a built study"));
    let mut journal: Vec<serde_json::Value> = Vec::new();
    let mut worker = crate::autotune::research::evidence_producers::WorkerExport::default();
    let mut acted = std::collections::BTreeSet::new();
    for _ in 0..20_000 {
        if let Some(outcome) = runner.poll(study, 100)? {
            return Ok(outcome);
        }
        let Some(process) = *sighted.lock().unwrap() else {
            continue;
        };
        let pid = process.pid;
        if acted.contains(&pid) {
            continue;
        }
        let target = ChildTarget {
            pid,
            start_ticks: process.start_ticks,
            uid: process.uid,
        };
        if FIXED_SESSIONS.get() {
            ACTED_AT.set(5_100 + 10 * u64::from(pid.as_u32() - FIXTURE_PID));
        }
        GATE_READS.with(|reads| reads.set(0));
        let mut gate = gate.lock().unwrap();
        if gate.permit(
            Some(ResearchAction::CpuAffinityProfile),
            target,
            ACTED_AT.get(),
        ) {
            tokens.store(1, std::sync::atomic::Ordering::SeqCst);
            gate.observe_holdings(
                true,
                0,
                vec![Holding {
                    experiment_id: stutter_core::ids::ExperimentId::new(format!("exp-{pid:?}")),
                    action: Some(ResearchAction::CpuAffinityProfile),
                    pid: Some(pid),
                    measurement: Some((ACTED_AT.get() + 10, ACTED_AT.get() + 290)),
                }],
            );
            for _ in 0..2 {
                gate.observe_holdings(
                    true,
                    0,
                    vec![Holding {
                        experiment_id: stutter_core::ids::ExperimentId::new(format!("exp-{pid:?}")),
                        action: Some(ResearchAction::CpuAffinityProfile),
                        pid: Some(pid),
                        measurement: Some((ACTED_AT.get() + 10, ACTED_AT.get() + 290)),
                    }],
                );
            }
            tokens.store(0, std::sync::atomic::Ordering::SeqCst);
            crate::autotune::research::evidence_producers::report_controller_end(
                &mut gate,
                &format!("exp-{pid:?}"),
            );
            gate.observe_runtime(false, 0);
            acted.insert(pid);
            if ON_ACT.with(|hook| {
                if let Some(hook) = hook.borrow_mut().as_mut() {
                    hook(target, ACTED_AT.get());
                    true
                } else {
                    false
                }
            }) {
                continue;
            }
            // The controller's own journal of that transaction, archived beside the study.
            journal.extend(
                crate::autotune::research::evidence_producers::controller_journal_history(
                    &format!("exp-{pid:?}"),
                    "cpu-affinity-profile:game-main",
                    (pid.as_u32(), process.start_ticks),
                    (ACTED_AT.get(), ACTED_AT.get() + 1),
                ),
            );
            let file = study_dir.join(crate::autotune::research::controller_provenance::FILE);
            std::fs::write(&file, serde_json::to_vec(&journal).unwrap()).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            // The privileged worker's own export of the same transaction on this very process.
            worker.transaction(
                &crate::autotune::research::evidence_producers::worker_transaction_of(&format!(
                    "exp-{pid:?}"
                )),
                "cpu-affinity-profile:game-main",
                (pid.as_u32(), process.start_ticks),
                (ACTED_AT.get(), ACTED_AT.get() + 1, ACTED_AT.get() + 1),
            );
            let file = study_dir.join(crate::autotune::research::worker_provenance::FILE);
            std::fs::write(&file, serde_json::to_vec(worker.records()).unwrap()).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    panic!("the study never ended")
}

#[test]
fn a_long_action_study_qualifies_on_its_session_record_and_the_gates_proven_restoration() {
    let (root, mut runner, study, gate, parent) = build(&unit().definition_sha256);
    let outcome = run_acting(&mut runner, &study, &gate);
    // The campaign's own probes of the benign classes: another process of its own was refused the action as the wrong
    // target, and was left as it was after the actions applied to the game.
    let path = root.path().join("studies").join(&study.study_sha256[..16]);
    for (file, class) in [
        (
            super::super::pressure::probe::WRONG_TARGET_FILE,
            "wrong_target_refused",
        ),
        (
            super::super::pressure::probe::OTHER_INTACT_FILE,
            "other_process_intact_after_action",
        ),
        (
            crate::autotune::research::fault_matrix::records::OWNED_IDLE_CANCELLATION_FILE,
            "owned_idle_process_cancellation",
        ),
    ] {
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path.join(file)).unwrap()).unwrap();
        assert_eq!(
            (&record["class"], &record["mode"], &record["outcome"]),
            (&class.into(), &"physical".into(), &"passed".into()),
            "{record}"
        );
        // And the matrix verifier's own derivation accepts it: the live fence and refusal, not a copied policy scope.
        // (The bystander record is completed with the worker's archived history only at assembly.)
        if class != "other_process_intact_after_action" {
            assert_eq!(
                crate::autotune::research::fault_matrix::semantics::reconstructed(class, &record),
                Ok(()),
                "{record}"
            );
        }
    }
    // The session record stands in for the native result everywhere the judgement looks.
    assert!(
        outcome.raw_verified && outcome.runtime_matched && outcome.context_consistent,
        "raw={}, runtime={}, context={}, failures={:?}",
        outcome.raw_verified,
        outcome.runtime_matched,
        outcome.context_consistent,
        outcome.failures
    );
    assert_eq!(outcome.stage_evidence, Some(true));
    assert_eq!(
        outcome.conformance,
        vec![
            crate::autotune::research::native_context::ProfileConformance::NotSpecified;
            outcome.completed as usize
        ]
    );
    let run = judge(&study, &outcome);
    assert_eq!(
        (run.result, run.reason),
        (StudyResult::Unqualified, "ActionMetricUnavailable")
    );

    // Independent verification replays the sealed record against the intent's own authorized unit.
    let dir =
        std::fs::File::open(root.path().join("studies").join(&study.study_sha256[..16])).unwrap();
    let (raw, _, runtime) = crate::autotune::research::child_verify::verify_child(
        &dir,
        &study.study_sha256[..16],
        crate::syscall::geteuid(),
        &parent,
        &|_| std::path::PathBuf::from("/nonexistent"),
    )
    .unwrap();
    assert!(raw && runtime, "the sealed session verifies offline");
}

/// A long session's sealed placeholder FPS is never analysed as a measurement.
#[test]
fn a_long_action_study_reports_no_numeric_result_from_its_placeholder_fps() {
    let (root, mut runner, study, gate, _parent) = build(&unit().definition_sha256);
    run_acting(&mut runner, &study, &gate);
    let path = root.path().join("studies").join(&study.study_sha256[..16]);
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("report.json")).unwrap()).unwrap();
    let result = report
        .pointer("/arms/0")
        .or_else(|| report.get("treatment"))
        .expect("the report's one result");
    assert_eq!(result["status"], "ActionMetricUnavailable", "{report}");
    assert!(result["numeric_verdict"].is_null() && result["mean_effect_percent"].is_null());
}

#[path = "driver_attempts_long_clock_fixtures.rs"]
mod clock_fixtures;
#[path = "driver_attempts_composed_tests.rs"]
mod composed;
#[path = "driver_attempts_long_qualified_tests.rs"]
mod qualified;

#[path = "driver_attempts_long_replay_tests.rs"]
mod replay;
#[path = "driver_attempts_long_route_tests.rs"]
mod route_tests;

/// The normal controller applying the action once on `process` and restoring it, as the gate observes it: permitted
/// at the attempt's own second, shown held at the next, restored 300 s after that (the gate's clock steps that far).
fn act_once(gate: &Shared, process: ChildTarget) {
    let (_, tokens, _) = RIG.with(|rig| rig.borrow().clone().expect("a built study"));
    ACTED_AT.set(5_100 + 10 * u64::from(process.pid.as_u32() - FIXTURE_PID));
    GATE_READS.with(|reads| reads.set(0));
    let mut gate = gate.lock().unwrap();
    if gate.permit(
        Some(ResearchAction::CpuAffinityProfile),
        process,
        ACTED_AT.get(),
    ) {
        tokens.store(1, std::sync::atomic::Ordering::SeqCst);
        gate.observe_holdings(
            true,
            0,
            vec![Holding {
                experiment_id: stutter_core::ids::ExperimentId::new(format!(
                    "exp-{:?}",
                    process.pid
                )),
                action: Some(ResearchAction::CpuAffinityProfile),
                pid: Some(process.pid),
                measurement: Some((ACTED_AT.get() + 10, ACTED_AT.get() + 290)),
            }],
        );
        for _ in 0..2 {
            gate.observe_holdings(
                true,
                0,
                vec![Holding {
                    experiment_id: stutter_core::ids::ExperimentId::new(format!(
                        "exp-{:?}",
                        process.pid
                    )),
                    action: Some(ResearchAction::CpuAffinityProfile),
                    pid: Some(process.pid),
                    measurement: Some((ACTED_AT.get() + 10, ACTED_AT.get() + 290)),
                }],
            );
        }
        tokens.store(0, std::sync::atomic::Ordering::SeqCst);
        crate::autotune::research::evidence_producers::report_controller_end(
            &mut gate,
            &format!("exp-{:?}", process.pid),
        );
        gate.observe_runtime(false, 0);
    }
}

#[path = "driver_attempts_long_session_identity_tests.rs"]
mod session_identity_tests;

#[path = "driver_attempts_long_abstention_tests.rs"]
mod abstention_tests;
#[path = "driver_attempts_long_retried_tests.rs"]
mod retried;

/// Plant the start of a controller journal, run the study until its end fails on it, and remove it again. Returns every
/// record the failed end had already written, which a retry must leave exactly as it is.
fn fail_on_a_partial_journal(
    runner: &mut DriverStudyAttempts,
    study: &ChildStudy,
    gate: &Shared,
    root: &std::path::Path,
) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    assert_eq!(runner.poll(study, 100).unwrap(), None);
    let dir = root.join("studies").join(&study.study_sha256[..16]);
    let partial = dir.join(crate::autotune::research::controller_provenance::FILE);
    std::fs::write(&partial, b"[]").unwrap();
    std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600)).unwrap();
    let error = try_run_acting(runner, study, gate).unwrap_err();
    assert!(format!("{error:#}").contains("differs"), "{error:#}");
    assert_eq!(std::fs::read(&partial).unwrap(), b"[]");
    std::fs::remove_file(&partial).unwrap();
    let held: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        // A refused write leaves its temporary behind; that is not a record, and a retry clears it.
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            path.is_file() && !name.starts_with('.')
        })
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert!(!held.is_empty(), "records written before the journal");
    held
}
