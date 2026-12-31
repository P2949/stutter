//! The control through the executor itself: a load only in the loaded attempt, and a sealed record the verdict's own
//! readers accept, from the resident observer's epochs of the game.

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

use super::*;
use crate::{
    autotune::research::{
        AttemptSlot, ProtonSource, ResearchAction, ResearchIntentV1, ResearchTool,
        action_child::ChildTarget,
        child_study::plan,
        dispatch_context::{ArmSpec, DispatchContextV1},
        driver::{AttemptHost, Progress},
        evidence_producers::WorkerExport,
        long_receipt::{LongSessionRecord, SessionProcess},
        pressure_control,
        resident_observer::ResidentObserver,
    },
    metrics::{IntervalRecord, LatencyHistogram},
    process_tree::TaskClass,
};

const ACTION: ResearchAction = ResearchAction::CpuAffinityProfile;
// Above the kernel's largest pid (2^22), so no live process or thread of this host can ever carry it.
const PID: u32 = 4_194_999;
const TICKS: u64 = 99;

#[derive(Default)]
struct Seen {
    treatment: Option<Treatment>,
    health_blocked: bool,
    withheld: bool,
    index: Option<u32>,
    game: Option<ChildTarget>,
}

struct Host(Arc<Mutex<Seen>>);

impl AttemptHost for Host {
    fn safe_window(&mut self) -> bool {
        true
    }
    fn arm_spec(&mut self, _: &AttemptSlot) -> anyhow::Result<ArmSpec> {
        unreachable!("nothing is launched")
    }
    fn launch(&mut self, _: &AttemptSlot, _: &DispatchContextV1) -> anyhow::Result<()> {
        unreachable!("nothing is launched")
    }
    fn poll(&mut self) -> Progress {
        Progress::Running
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn attempt_index(&mut self) -> Option<u32> {
        Some(self.0.lock().unwrap().index.unwrap_or(1))
    }
    fn attempt_treatment(&mut self) -> Option<Treatment> {
        self.0.lock().unwrap().treatment
    }
    fn game_process(&mut self) -> Option<ChildTarget> {
        Some(self.0.lock().unwrap().game.unwrap_or_else(target))
    }
    fn health_blocked(&mut self) -> bool {
        self.0.lock().unwrap().health_blocked
    }
    fn cpu_pressure_withheld(&mut self) -> bool {
        self.0.lock().unwrap().withheld
    }
}

fn target() -> ChildTarget {
    ChildTarget {
        pid: stutter_core::ids::Pid::new(PID),
        start_ticks: TICKS,
        uid: crate::syscall::geteuid(),
    }
}

fn parent() -> ResearchIntentV1 {
    let mut intent = crate::autotune::research::tests::intent();
    intent.uid = crate::syscall::geteuid();
    intent.source_sha256 = crate::autotune::research::deploy_receipt::own_source_identity();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.actions = vec![ACTION];
    intent.diagnosis_cases = true;
    intent.issued_unix_seconds = 500;
    intent.deadline_unix_seconds = 10_000;
    // Room for what the study writes, including the campaign's own files.
    intent.max_evidence_bytes = 64 * 1024 * 1024;
    intent
}

struct Rig {
    root: tempfile::TempDir,
    seen: Arc<Mutex<Seen>>,
    attempts: DriverStudyAttempts,
    study: ChildStudy,
}

fn rig() -> Rig {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let seen: Arc<Mutex<Seen>> = Default::default();
    let parent = parent();
    let study = plan(&parent)
        .unwrap()
        .into_iter()
        .find(|study| study.stage == Stage::PressureControl(ACTION))
        .expect("an intent that authorizes owned pressure plans its control");
    let mut attempts = DriverStudyAttempts::new(
        std::fs::File::open(root.path()).unwrap(),
        parent,
        Box::new(Host(seen.clone())),
        Box::new(|| 1_300),
        Box::new(|| Ok(())),
        Box::new(|_| std::path::PathBuf::new()),
        Box::new(|_| anyhow::bail!("no study is begun")),
    );
    attempts.pressure.worker = Some(|| {
        let mut command = Command::new("sh");
        command.args(["-c", "while :; do :; done"]);
        command
    });
    // The game here is not a real process: its allowed CPUs are this test's own.
    attempts.pressure.target_cpus = std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .map(|list| list.trim().to_owned());
    Rig {
        root,
        seen,
        attempts,
        study,
    }
}

/// One interval a second of the game: 2 ms delays before the load starts at 1060, 9 ms under it.
fn window() -> Vec<AttemptResident> {
    let mut observer = ResidentObserver::default();
    observer.arm(target(), Some(1), 1_000);
    for at in 999..=1_301u64 {
        let delay = if at > 1_060 { 9_000_000 } else { 2_000_000 };
        let mut histogram = LatencyHistogram::new();
        for _ in 0..100 {
            histogram.record(delay);
        }
        let source_ms = (at - 1) * 1_000;
        let timing = fixture_scheduler_timing(source_ms, 1);
        let record = IntervalRecord {
            elapsed_ms: source_ms,
            scheduler_timing: Some(timing),
            process_pid: Some(PID),
            process_start_ticks: Some(TICKS),
            class: TaskClass::Game,
            samples: 100,
            max_ns: delay,
            histogram: histogram.snapshot(),
            ..Default::default()
        };
        observer.observe_intervals_at(&[record], 0, at);
    }
    observer.freeze(1_301)
}

fn fixture_scheduler_timing(
    source_ms: u64,
    unix_origin: u64,
) -> crate::metrics::source_clock::SchedulerTiming {
    use crate::metrics::source_clock::{
        ClockBracket, MonitorClockAnchor, SchedulerSpan, SchedulerTiming,
    };
    let monotonic = 1_000_000_000_000u64;
    let realtime = unix_origin * 1_000_000_000;
    let origin = ClockBracket {
        monotonic_before_ns: monotonic,
        boottime_ns: monotonic + 10,
        realtime_ns: realtime + 10,
        monotonic_after_ns: monotonic + 20,
    };
    let wakeup = origin.monotonic_after_ns + source_ms * 1_000_000;
    let capture = ClockBracket {
        monotonic_before_ns: wakeup + 100,
        boottime_ns: wakeup + 110,
        realtime_ns: realtime + source_ms * 1_000_000 + 110,
        monotonic_after_ns: wakeup + 120,
    };
    SchedulerTiming {
        anchor: MonitorClockAnchor {
            boot_id: "00000000-0000-0000-0000-000000000001".into(),
            origin,
        },
        capture,
        span: SchedulerSpan {
            wakeup_ns: wakeup,
            switch_ns: wakeup + 10,
        },
    }
}

/// What the study holds when it is sealed: the gate's receipt and the worker's export of the action under the load.
fn sealed_study(rig: &Rig) -> (std::fs::File, BTreeMap<u32, AttemptEvidenceV1>) {
    let dir = rig.root.path().join("studies/one");
    for private in [
        rig.root.path().join("studies"),
        dir.clone(),
        dir.join("evidence"),
    ] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let handle = std::fs::File::open(&dir).unwrap();
    let uid = crate::syscall::geteuid();
    let receipts = serde_json::json!([{
        "action": "CpuAffinityProfile", "pid": PID, "start_ticks": TICKS, "uid": uid,
        "permitted_unix": 1_069, "applied_unix": 1_070, "settled_unix": 1_280,
        "transaction": "tx", "peak_tokens": 1,
        "original": crate::autotune::research::evidence_producers::kernel_state_json(PID, TICKS, uid),
        "applied": crate::autotune::research::evidence_producers::kernel_state_applied_json(PID, TICKS, uid),
        "restored": crate::autotune::research::evidence_producers::kernel_state_json(PID, TICKS, uid),
    }]);
    let mut export = WorkerExport::default();
    export.transaction(
        "tx",
        "cpu-affinity-profile:game-main",
        (PID, TICKS),
        (1_069, 1_070, 1_280),
    );
    let bytes = serde_json::to_vec(&receipts).unwrap();
    crate::autotune::research::report_store::write_new(&handle, "action-receipts.json", &bytes)
        .unwrap();
    crate::autotune::research::evidence_producers::write_worker_export(&dir, export.records());
    let session = LongSessionRecord {
        unit_id: "unit".into(),
        definition_sha256: "a".repeat(64),
        started_unix: 1_000,
        ended_unix: 1_301,
        measurement_started_ms: 1_000_000,
        measurement_ended_ms: 1_301_000,
        settlement_started_ms: Some(1_301_000),
        settled_at_ms: Some(1_301_000),
        process: SessionProcess {
            pid: stutter_core::ids::Pid::new(PID),
            start_ticks: TICKS,
            uid,
        },
        phases: Vec::new(),
        max_poll_gap_seconds: Some(1),
        input: None,
        settled: true,
        display_sha256: Some("9".repeat(64)),
        runtime: None,
        scene: None,
    };
    let evidence = BTreeMap::from([(
        1,
        AttemptEvidenceV1 {
            identity: None,
            thermal: crate::autotune::research::thermal::ThermalContext::steady_fixture(),
            schema_version: 1,
            slot_index: 1,
            average_fps: 1.0,
            native_completion: None,
            long_session: Some(Box::new(session)),
        },
    )]);
    // What the study has archived by the time it is sealed: the attempt's evidence and its observed window.
    let attempts = std::fs::File::open(dir.join("evidence")).unwrap();
    crate::autotune::research::report_store::write_new(
        &attempts,
        "0001.json",
        &serde_json::to_vec(&evidence[&1]).unwrap(),
    )
    .unwrap();
    let rows: Vec<_> = window()
        .iter()
        .map(crate::autotune::research::resident_observer::window_record)
        .collect();
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &dir,
        crate::autotune::research::resident_observer::WINDOWS_FILE,
        &rows,
    );
    (handle, evidence)
}

#[test]
fn the_load_runs_only_in_the_loaded_attempt_and_stops_with_it_or_a_health_stop() {
    let mut rig = rig();
    let study = rig.study.clone();
    let at = |rig: &mut Rig, now: u64, treatment: Treatment, running: bool| {
        rig.seen.lock().unwrap().treatment = Some(treatment);
        rig.attempts.tick_pressure(&study, now, running);
        rig.attempts.pressure_loading()
    };
    // The untreated attempt never loads, however long it runs.
    for now in [100, 200, 500] {
        assert!(!at(&mut rig, now, Treatment::Off, true));
    }
    assert!(!at(&mut rig, 1_000, Treatment::On, true), "baseline first");
    assert!(at(&mut rig, 1_060, Treatment::On, true));
    // The attempt ending stops the load.
    assert!(!at(&mut rig, 1_070, Treatment::On, false));
    // A health stop ends a running load at once.
    let mut other = self::rig();
    assert!(!at(&mut other, 1_000, Treatment::On, true));
    assert!(at(&mut other, 1_060, Treatment::On, true));
    other.seen.lock().unwrap().health_blocked = true;
    assert!(!at(&mut other, 1_061, Treatment::On, true));
    assert!(other.attempts.pressure.finished.is_none());
}

#[test]
fn a_finished_control_is_sealed_from_the_games_epochs_and_the_verdicts_readers_accept_it() {
    let mut rig = rig();
    let study = rig.study.clone();
    let windows = window();
    let (dir, evidence) = sealed_study(&rig);
    // Without a finished session there is nothing to seal, whatever else is there.
    assert_eq!(
        rig.attempts
            .with_pressure_control(&study, Some(true), &dir, &windows, &evidence),
        Some(false)
    );
    // An observer of its own watches the load's workers, as the resident's sampler thread does.
    let mut observer = ResidentObserver::default();
    observer.arm(target(), Some(1), 1_000);
    rig.seen.lock().unwrap().treatment = Some(Treatment::On);
    for now in (1_000..=1_300).step_by(10) {
        if now == 1_300 {
            // Long enough for the workers to be charged CPU time.
            std::thread::sleep(std::time::Duration::from_millis(200));
            observer.observe_load_at(now - 1);
        }
        rig.attempts.tick_pressure(&study, now, true);
        let workers = rig
            .attempts
            .pressure
            .session
            .as_ref()
            .map_or_else(Vec::new, |session| session.load_workers());
        if !workers.is_empty() {
            observer.watch_load(workers);
            observer.observe_load_at(now);
        }
    }
    let observed =
        crate::autotune::research::resident_observer::guard_events::record(&observer.freeze(1_300));
    let events_file = crate::autotune::research::resident_observer::guard_events::FILE;
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &rig.root.path().join("studies/one"),
        events_file,
        observed.as_array().unwrap(),
    );
    assert!(!rig.attempts.pressure_loading(), "the load was joined");
    assert_eq!(
        rig.attempts
            .with_pressure_control(&study, Some(true), &dir, &windows, &evidence),
        Some(true)
    );
    let campaign = std::fs::File::open(rig.root.path()).unwrap();
    let parent = parent();
    let binary = crate::autotune::research::deploy_receipt::own_binary_sha256().unwrap();
    let controls = ["one".to_owned()];
    let digest = parent.digest().unwrap();
    assert_eq!(
        pressure_control::status(
            &campaign,
            &[],
            (&digest, &parent.boot_id),
            (parent.issued_unix_seconds, parent.deadline_unix_seconds),
            &binary,
            1_301,
        ),
        Err("NoPressureControl"),
        "a record outside the qualified controls counts for nothing"
    );
    assert_eq!(
        pressure_control::status(
            &campaign,
            &controls,
            (&digest, &parent.boot_id),
            (parent.issued_unix_seconds, parent.deadline_unix_seconds),
            &binary,
            1_301,
        ),
        Ok(())
    );
    let study_dir = rig.root.path().join("studies/one");
    let handle = std::fs::File::open(&study_dir).unwrap();
    let uid = crate::syscall::geteuid();
    assert_eq!(
        pressure_control::replay(&handle, uid, &parent, &binary),
        Ok(())
    );
    // Without the observer's own readings the session's account of its load stands for nothing.
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &study_dir,
        events_file,
        &[],
    );
    assert_eq!(
        pressure_control::replay(&handle, uid, &parent, &binary),
        Err("PressureLoadNotSeenByTheObserver")
    );
    // Readings of the very same workers, but in another cgroup than the one the load record names, are not its readings.
    let moved: Vec<serde_json::Value> = serde_json::from_str(
        &serde_json::to_string(&observed)
            .unwrap()
            .replace("/fixture/", "/elsewhere/"),
    )
    .unwrap();
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &study_dir,
        events_file,
        &moved,
    );
    assert_eq!(
        pressure_control::replay(&handle, uid, &parent, &binary),
        Err("PressureLoadNotSeenByTheObserver")
    );
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &study_dir,
        events_file,
        observed.as_array().unwrap(),
    );
    // Measured by another binary than the one the campaign recorded.
    assert_eq!(
        pressure_control::replay(&handle, uid, &parent, &"f".repeat(64)),
        Err("PressureControlForAnotherBinary")
    );
    // The record agrees with itself, but the study it claims to come from no longer says the same.
    let receipts = study_dir.join("action-receipts.json");
    std::fs::remove_file(&receipts).unwrap();
    std::fs::write(&receipts, b"[]").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&receipts, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        pressure_control::replay(&handle, uid, &parent, &binary),
        Err("PressureControlNotFromTheStudy")
    );
}

/// The gate the controller asks is closed for the whole untreated attempt and the loaded attempt's baseline, and opens
/// only while the campaign's load runs.
#[test]
fn the_gate_permits_the_action_only_while_the_campaigns_load_runs() {
    use crate::autotune::research::action_gate::ActionGate;
    let mut rig = rig();
    let study = rig.study.clone();
    let gate: crate::autotune::research::action_gate::SharedActionGate =
        Arc::new(Mutex::new(ActionGate::unarmed(Box::new(|| Some(0)))));
    rig.attempts.gate = Some(gate.clone());
    rig.attempts.treatment_study = true;
    let permitted = |rig: &mut Rig, now: u64, treatment: Treatment| {
        rig.seen.lock().unwrap().treatment = Some(treatment);
        rig.attempts.tick_pressure(&study, now, true);
        rig.attempts.arm_gate_for(&study);
        gate.lock().unwrap().permit(Some(ACTION), target(), now)
    };
    assert!(!permitted(&mut rig, 100, Treatment::Off));
    assert!(!permitted(&mut rig, 1_000, Treatment::On), "baseline");
    assert!(permitted(&mut rig, 1_060, Treatment::On), "under load");
}

/// A cancellation or an abort through the executor's own entry points stops a running load at once.
#[test]
fn aborting_the_study_stops_a_running_load() {
    use crate::autotune::research::study_executor::StudyAttempts;
    for through_outcome in [false, true] {
        let mut rig = rig();
        let study = rig.study.clone();
        rig.seen.lock().unwrap().treatment = Some(Treatment::On);
        rig.attempts.tick_pressure(&study, 1_000, true);
        rig.attempts.tick_pressure(&study, 1_060, true);
        assert!(rig.attempts.pressure_loading());
        if through_outcome {
            let _ = StudyAttempts::abort_outcome(&mut rig.attempts, &study);
        } else {
            let _ = StudyAttempts::abort(&mut rig.attempts);
        }
        assert!(!rig.attempts.pressure_loading());
        assert!(rig.attempts.pressure.finished.is_none());
    }
}

/// A long attempt shows its renderer by the complete runtime its game had mapped, never by a partial or absent one.
#[test]
fn a_long_sessions_matched_runtime_authenticates_its_renderer() {
    use crate::autotune::research::loaded_runtime::{RuntimeBinding, RuntimeWitness};
    let rig = rig();
    let (_dir, evidence) = sealed_study(&rig);
    let with = |runtime: Option<RuntimeWitness>| {
        let mut item = evidence[&1].clone();
        item.long_session.as_mut().unwrap().runtime = runtime;
        item
    };
    let bound = |item: &AttemptEvidenceV1| {
        super::super::resident::renderer_authenticated_natively(Some(item))
    };
    assert!(bound(&with(Some(RuntimeWitness::fixture_matched()))));
    let mut other = RuntimeWitness::fixture_matched();
    other.binding = RuntimeBinding::Mismatched;
    let mut partial = RuntimeWitness::fixture_matched();
    partial.runtime.vkd3d_loaded = false;
    for runtime in [None, Some(other), Some(partial)] {
        assert!(!bound(&with(runtime)));
    }
}

/// Near the end of the load the campaign asks for the kept action back, so its restore falls inside the load.
#[test]
fn release_is_requested_only_as_the_load_is_about_to_end() {
    use crate::autotune::research::action_gate::ActionGate;
    let mut rig = rig();
    let study = rig.study.clone();
    let gate: crate::autotune::research::action_gate::SharedActionGate =
        Arc::new(Mutex::new(ActionGate::unarmed(Box::new(|| Some(0)))));
    rig.attempts.gate = Some(gate.clone());
    rig.seen.lock().unwrap().treatment = Some(Treatment::On);
    let mut asked = |now: u64| {
        rig.attempts.tick_pressure(&study, now, true);
        rig.attempts.request_settlement(&study, now, true);
        let mut gate = gate.lock().unwrap();
        let requested = gate.take_release_request();
        assert!(!gate.take_release_request(), "a request is taken once");
        requested
    };
    assert!(!asked(1_000), "baseline");
    assert!(!asked(1_060), "the load just started");
    assert!(!asked(1_200));
    // The load runs from 1060 to 1300; the lead is 45 s.
    assert!(asked(1_255));
}

/// An untreated and a treated attempt in which the game never waited as long as the scheduler-pressure trigger.
fn quiet_pair() -> Vec<AttemptResident> {
    let mut observer = ResidentObserver::default();
    for (slot, start) in [(0, 500u64), (1, 1_000)] {
        observer.arm(target(), Some(slot), start);
        for at in start - 1..=start + 301 {
            let mut histogram = LatencyHistogram::new();
            for _ in 0..100 {
                histogram.record(100_000);
            }
            let record = IntervalRecord {
                elapsed_ms: at * 1_000,
                process_pid: Some(PID),
                process_start_ticks: Some(TICKS),
                class: TaskClass::Game,
                samples: 100,
                max_ns: 100_000,
                histogram: histogram.snapshot(),
                ..Default::default()
            };
            observer.observe_intervals_at(&[record], 0, at);
        }
        observer.end_attempt(start + 301);
    }
    observer.freeze(1_302)
}

/// A diagnosis study end to end in the driver: truths frozen before the attempt, the case's record derived from the
/// archived window, and replayed from the same files.
#[test]
fn a_diagnosis_study_freezes_its_truths_then_records_the_row_its_own_files_give() {
    use crate::autotune::research::{
        oracle_cases::{diagnosis_campaign, diagnosis_case::DiagnosisCase},
        resident_observer::{archive, guard_events},
    };
    let mut rig = rig();
    let study = plan(&parent())
        .unwrap()
        .into_iter()
        .find(|study| study.stage == Stage::Diagnosis(DiagnosisCase::CleanIdle))
        .expect("owned pressure plans the cases");
    let (dir, evidence) = sealed_study(&rig);
    let truth = rig.root.path().join("oracle-truth-campaign.json");
    rig.attempts.tick_pressure(&study, 900, false);
    let committed = std::fs::read(&truth).expect("frozen before any attempt");
    rig.seen.lock().unwrap().treatment = Some(Treatment::On);
    rig.attempts.tick_pressure(&study, 1_000, true);
    rig.attempts.tick_pressure(&study, 1_300, false);
    assert_eq!(std::fs::read(&truth).unwrap(), committed, "never rewritten");

    // The untreated attempt completed too.
    let mut evidence = evidence;
    let mut untreated = evidence[&1].clone();
    untreated.slot_index = 0;
    if let Some(session) = untreated.long_session.as_mut() {
        (session.started_unix, session.ended_unix) = (500, 801);
    }
    let attempts = std::fs::File::open(rig.root.path().join("studies/one/evidence")).unwrap();
    crate::autotune::research::report_store::write_new(
        &attempts,
        "0000.json",
        &serde_json::to_vec(&untreated).unwrap(),
    )
    .unwrap();
    evidence.insert(0, untreated);

    // The windows the study archived, with the planner's own passes, and their raw events.
    let windows = quiet_pair();
    let mut rows: Vec<_> = windows
        .iter()
        .map(crate::autotune::research::resident_observer::window_record)
        .collect();
    for row in &mut rows {
        row["evaluations"] = 30.into();
    }
    archive::rewrite_for_test(
        &rig.root.path().join("studies/one"),
        crate::autotune::research::resident_observer::WINDOWS_FILE,
        &rows,
    );
    let events = guard_events::record(&windows);
    archive::rewrite_for_test(
        &rig.root.path().join("studies/one"),
        guard_events::FILE,
        events.as_array().unwrap(),
    );
    assert_eq!(
        rig.attempts
            .with_pressure_control(&study, None, &dir, &windows, &evidence),
        Some(true)
    );
    let uid = crate::syscall::geteuid();
    let processes = crate::autotune::research::child_verify_rules::processes_of(&evidence);
    let replay = |case| {
        diagnosis_campaign::replay(
            &dir,
            uid,
            case,
            &processes,
            &[Treatment::Off, Treatment::On],
        )
    };
    let record = replay(DiagnosisCase::CleanIdle).expect("replayed from the same files");
    assert!(
        record.row.is_some() && record.refused.is_none(),
        "{:?}",
        record.refused
    );
    assert_eq!(record.untreated, Some(0));
    assert_eq!(
        replay(DiagnosisCase::Contention),
        Err("DiagnosisRowNotFromTheStudy")
    );
    // The other cases have no record yet, so there is no capture.
    assert!(
        !rig.root
            .path()
            .join("oracle-capture-campaign.json")
            .exists()
    );
}

#[test]
fn a_contention_case_loads_only_while_its_attempt_runs() {
    use crate::autotune::research::oracle_cases::diagnosis_case::DiagnosisCase;
    let mut rig = rig();
    let study = plan(&parent())
        .unwrap()
        .into_iter()
        .find(|study| study.stage == Stage::Diagnosis(DiagnosisCase::Contention))
        .unwrap();
    rig.seen.lock().unwrap().treatment = Some(Treatment::Off);
    rig.attempts.tick_pressure(&study, 990, true);
    assert!(!rig.attempts.pressure.diagnosis_loading(), "untreated");
    rig.seen.lock().unwrap().treatment = Some(Treatment::On);
    rig.attempts.tick_pressure(&study, 1_000, true);
    assert!(rig.attempts.pressure.diagnosis_loading());
    rig.attempts.tick_pressure(&study, 1_060, false);
    assert!(!rig.attempts.pressure.diagnosis_loading());
}

#[path = "driver_attempts_compile_tests.rs"]
mod compiling;
#[path = "driver_attempts_stream_tests.rs"]
mod streaming;

#[path = "driver_attempts_pressure_withheld_tests.rs"]
mod withheld;
