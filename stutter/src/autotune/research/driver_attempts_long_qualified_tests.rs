use super::*;

/// No receipts is not, by itself, a justified abstention: without the planner's own observation of every attempt a
/// study in which nothing was applied is simply an action study with no evidence.
#[test]
fn nothing_applied_without_the_planners_observation_is_not_a_justified_abstention() {
    let (_root, mut runner, study, _gate, _parent) = build(&unit().definition_sha256);
    // A controller that never ran leaves no receipts either: nothing here ever lets the gate act.
    let outcome = loop {
        if let Some(outcome) = runner.poll(&study, 100).unwrap() {
            break outcome;
        }
    };
    assert!(!outcome.action_not_indicated, "no planner observation");
    let run = judge(&study, &outcome);
    assert_ne!(run.reason, "ActionNotIndicated");
}

/// What the resident runtime observed of each attempt's game process is kept beside the study as raw counters, one
/// window per attempt on its own process, and survives only as that: nothing is stated, derived or decided here.
#[test]
fn every_attempts_observed_window_is_kept_beside_the_study_as_raw_counters() {
    use crate::{
        autotune::research::resident_observer::{SharedResident, WINDOWS_FILE},
        metrics::{IntervalRecord, LatencyHistogram},
        process_tree::TaskClass,
    };
    let (root, runner, study, _gate, _parent) = build(&unit().definition_sha256);
    // The fixture sessions sit at synthetic unix times: the observers stamp their epochs from a clock that walks them.
    crate::autotune::research::resident_observer::TEST_CLOCK
        .with(|clock| clock.set(Some(super::latency_fixtures::clock())));
    let resident: SharedResident = Default::default();
    let mut runner = runner.with_resident(resident.clone());
    let (sighted, _, _) = RIG.with(|rig| rig.borrow().clone().unwrap());
    let outcome = 'run: {
        for _ in 0..20_000 {
            if let Some(outcome) = runner.poll(&study, 100).unwrap() {
                break 'run outcome;
            }
            // The runtime's interval event for the game process the host attested.
            if let Some(process) = *sighted.lock().unwrap() {
                let mut histogram = LatencyHistogram::new();
                for _ in 0..50 {
                    histogram.record(700_000);
                }
                resident.lock().unwrap().observe_intervals(
                    &[IntervalRecord {
                        psi_read: true,
                        process_pid: Some(process.pid.as_u32()),
                        process_start_ticks: Some(process.start_ticks),
                        class: TaskClass::Game,
                        samples: 50,
                        max_ns: 700_000,
                        histogram: histogram.snapshot(),
                        ..Default::default()
                    }],
                    0,
                );
            }
        }
        panic!("the study never ended");
    };
    assert_eq!(outcome.completed, 8);
    let path = root.path().join("studies").join(&study.study_sha256[..16]);
    let windows =
        crate::autotune::research::resident_observer::archive::rows_for_test(&path, WINDOWS_FILE);
    assert_eq!(windows.len(), 8, "one window per attempt");
    let pids: std::collections::BTreeSet<_> =
        windows.iter().map(|w| w["pid"].as_u64().unwrap()).collect();
    assert_eq!(pids.len(), 8, "each on its own game process");
    assert!(windows.iter().all(|w| {
        w["lost_events"] == 0
            && w["invalid_intervals"] == 0
            && w["cpu_samples"].as_u64().unwrap() > 0
            && w["histogram"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["count"].as_u64().unwrap())
                .sum::<u64>()
                > 0
    }));
    // Persisted and acknowledged: nothing is left to write twice.
    assert!(resident.lock().unwrap().freeze(1).is_empty());
}

/// The sealed resident observation is derived from the raw windows and the attempt's own facts, and written only
/// when the real verifier accepts it for every completed attempt: an unbound renderer, a window missing for an
/// attempt or a sparse one leaves no record, and a campaign without it has no G3.
#[test]
fn the_sealed_resident_observation_is_derived_only_when_every_attempt_verifies() {
    use std::os::unix::fs::PermissionsExt;

    use crate::{
        autotune::research::{
            report::AttemptEvidenceV1,
            resident_observation,
            resident_observer::{AttemptResident, ResidentObserver},
        },
        metrics::{IntervalRecord, LatencyHistogram},
        process_tree::TaskClass,
    };
    let (root, mut runner, study, _gate, _parent) = build(&unit().definition_sha256);
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    let path = root.path().join("studies").join(&study.study_sha256[..16]);
    let dir = std::fs::File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    let evidence: std::collections::BTreeMap<u32, AttemptEvidenceV1> = (0..8u32)
        .map(|slot| {
            let mut record = session(&unit().definition_sha256);
            let target = attempt_process(slot);
            record.process = SessionProcess {
                pid: target.pid,
                start_ticks: target.start_ticks,
                uid,
            };
            let item = AttemptEvidenceV1 {
                schema_version: 1,
                slot_index: slot,
                average_fps: 1.0,
                native_completion: None,
                long_session: Some(Box::new(record)),
                thermal: crate::autotune::research::thermal::ThermalContext::steady_fixture(),
                identity: None,
            };
            (slot, item)
        })
        .collect();
    let windows = |intervals: u32| -> Vec<AttemptResident> {
        let mut observer = ResidentObserver::default();
        for slot in 0..8u32 {
            let target = attempt_process(slot);
            observer.arm(target, Some(slot), 5_010);
            let mut histogram = LatencyHistogram::new();
            for _ in 0..50 {
                histogram.record(700_000);
            }
            for _ in 0..intervals {
                observer.observe_intervals(
                    &[IntervalRecord {
                        psi_read: true,
                        process_pid: Some(target.pid.as_u32()),
                        process_start_ticks: Some(target.start_ticks),
                        class: TaskClass::Game,
                        samples: 50,
                        max_ns: 700_000,
                        histogram: histogram.snapshot(),
                        ..Default::default()
                    }],
                    0,
                );
                observer.observe_gpu(&crate::recorder::GpuSample {
                    render_node: Some("renderD128".into()),
                    ..Default::default()
                });
            }
            observer.end_attempt(6_190);
        }
        // These pids are not live processes, so the kernel shows no cgroup for them: the window carries what a real
        // process's /proc/<pid>/cgroup would have shown.
        let mut windows = observer.freeze(6_190);
        for window in &mut windows {
            window.cgroup = "/app.slice/game.scope".to_owned();
        }
        windows
    };
    let receipts = |bound_all: bool| {
        let items: Vec<_> = (0..8u32)
            .map(|slot| {
                let target = attempt_process(slot);
                serde_json::json!({
                    "attempt": slot, "pid": target.pid, "start_ticks": target.start_ticks, "uid": uid,
                    "source_bound_to_game": bound_all || slot != 3, "source_healthy": true, "snapshots": 5,
                })
            })
            .collect();
        let file = path.join("telemetry-receipts.json");
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        std::fs::write(&file, serde_json::to_vec(&items).unwrap()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let sealed = path.join(resident_observation::FILE);
    // One attempt's renderer was not bound to the game: no record.
    receipts(false);
    runner
        .seal_resident_observation(&dir, &windows(12), &evidence, &parent())
        .unwrap();
    assert!(!sealed.exists());
    // Too few samples to say the game was watched: no record.
    receipts(true);
    runner
        .seal_resident_observation(&dir, &windows(3), &evidence, &parent())
        .unwrap();
    assert!(!sealed.exists());
    // A window missing for an attempt: no record.
    let mut missing = windows(12);
    missing.pop();
    runner
        .seal_resident_observation(&dir, &missing, &evidence, &parent())
        .unwrap();
    assert!(!sealed.exists());
    // Everything observed: the record exists and the independent verifier accepts it.
    runner
        .seal_resident_observation(&dir, &windows(12), &evidence, &parent())
        .unwrap();
    let processes = crate::autotune::research::child_verify_rules::processes_of(&evidence);
    resident_observation::verify(&std::fs::read(&sealed).unwrap(), &processes).unwrap();
}

/// The whole measurement chain from the runtime's own events: per-attempt populations, frames, GPU samples and CPU
/// frequency events fed to the observer produce, at study end, the paired runnable-latency record G5 stands on,
/// with the guard facts read from the production objective-signal builder and the production decision applied by the
/// verifier. The action that shortened the tail in every pair decides Keep; with a guard fact missing there is no record.
#[test]
fn the_latency_record_is_derived_from_the_runtimes_own_events_and_decides_through_the_production_objective()
 {
    use crate::{
        autotune::research::{
            action_latency::{self, Decision},
            child_verify_rules::processes_of,
            resident_observer::SharedResident,
            treatment::{Treatment, treatments_of},
        },
        metrics::{IntervalRecord, LatencyHistogram},
        process_tree::TaskClass,
        recorder::{CpuFreqRecord, FrameEvent, GpuSample},
    };
    let run = |notice_proxy: bool| {
        let (root, runner, study, gate, _parent) = build(&unit().definition_sha256);
        // The fixture sessions sit at synthetic unix times: the observers stamp their epochs from a clock that walks them.
        crate::autotune::research::resident_observer::TEST_CLOCK
            .with(|clock| clock.set(Some(super::latency_fixtures::clock())));
        let resident: SharedResident = Default::default();
        let mut runner = runner.with_resident(resident.clone());
        let path = root.path().join("studies").join(&study.study_sha256[..16]);
        let mut acted = std::collections::BTreeSet::new();
        let mut schedule: Option<Vec<Treatment>> = None;
        let mut elapsed = 0u64;
        let mut outcome = None;
        let mut steps = 0u64;
        for _ in 0..20_000 {
            if let Some(done) = runner.poll(&study, 100).unwrap() {
                outcome = Some(done);
                break;
            }
            if schedule.is_none() && path.join("intent.json").is_file() {
                let intent: ResearchIntentV1 =
                    serde_json::from_slice(&std::fs::read(path.join("intent.json")).unwrap())
                        .unwrap();
                schedule = treatments_of(&intent).unwrap();
            }
            // The runtime's events concern the process the observer is armed on (the attested one).
            let (Some(process), Some(schedule)) =
                (resident.lock().unwrap().target(), schedule.as_ref())
            else {
                continue;
            };
            // The normal controller applies the action once in every attempt the gate allows, and restores it.
            let first = acted.insert(process.pid);
            if first {
                steps = 0;
                act_once(&gate, process);
            }
            // The action shortens the runnable tail from 20 ms to 1.5 ms in every attempt treated On.
            let on =
                schedule[(process.pid.as_u32() - super::FIXTURE_PID) as usize] == Treatment::On;
            let tail = if on { 1_500_000 } else { 20_000_000 };
            let mut histogram = LatencyHistogram::new();
            for _ in 0..450 {
                histogram.record(500_000);
            }
            for _ in 0..50 {
                histogram.record(tail);
            }
            let mut guard = resident.lock().unwrap();
            // The whole session arrives while its attempt runs: a process that has exited sends nothing more.
            for _ in 0..if first { 60 } else { 0 } {
                elapsed += 1_000;
                // Both clocks advance together from the synthetic monitor origin at 5,000 s.
                steps += 1;
                let at = 5_000 + (steps * 20).min(1_190);
                let source_ms = (at - 5_000) * 1_000 + elapsed / 1_000;
                let timing = super::clock_fixtures::fixture_scheduler_timing(source_ms, 5_000);
                let origin = crate::autotune::research::resident_observer::guard_events::origin::fixture_origin_on(
                    &timing.anchor,
                );
                guard.observe_intervals(
                    &[IntervalRecord {
                        psi_read: true,
                        // The source's clock agrees with the second the observer sees it, a millisecond apart each.
                        elapsed_ms: source_ms,
                        scheduler_timing: Some(timing),
                        process_pid: Some(process.pid.as_u32()),
                        process_start_ticks: Some(process.start_ticks),
                        class: TaskClass::Game,
                        samples: 500,
                        max_ns: tail,
                        histogram: histogram.snapshot(),
                        ..Default::default()
                    }],
                    0,
                );
                for frame in 0..5 {
                    guard.observe_frame_at(
                        &FrameEvent {
                            elapsed_ms: source_ms,
                            frametime_ms: 12.0 + f64::from(frame % 3),
                        },
                        at,
                        Some(origin.clone()),
                    );
                }
                guard.observe_gpu_at(
                    &GpuSample {
                        render_node: Some("renderD128".into()),
                        elapsed_ms: source_ms,
                        gpu_busy_percent: Some(60),
                        gpu_clock_mhz: Some(2_000),
                        temp_millidegrees: Some(60_000),
                        ..Default::default()
                    },
                    at,
                    Some(origin.clone()),
                );
                guard.observe_cpu_throttle(
                    source_ms,
                    crate::autotune::cpu_throttle::CpuCounters::steady(),
                    notice_proxy,
                );
                guard.observe_cpu_freq_at(
                    &CpuFreqRecord {
                        elapsed_ms: source_ms,
                        cpu: 0,
                        freq_khz: 4_000_000,
                        timestamp_ns: 1_000_000_000 + source_ms * 1_000_000,
                    },
                    at,
                );
            }
        }
        let outcome = outcome.expect("the study ended");
        (root, study, path, outcome)
    };
    let (_root, _study, path, outcome) = run(true);
    assert_eq!(outcome.completed, 8);
    let record = path.join(action_latency::FILE);
    assert!(
        record.is_file(),
        "every planned pair has its guarded population"
    );
    let intent: ResearchIntentV1 =
        serde_json::from_slice(&std::fs::read(path.join("intent.json")).unwrap()).unwrap();
    let evidence: std::collections::BTreeMap<
        u32,
        crate::autotune::research::report::AttemptEvidenceV1,
    > = std::fs::read_dir(path.join("evidence"))
        .unwrap()
        .flatten()
        .map(|entry| {
            let item: crate::autotune::research::report::AttemptEvidenceV1 =
                serde_json::from_slice(&std::fs::read(entry.path()).unwrap()).unwrap();
            (item.slot_index, item)
        })
        .collect();
    let result = action_latency::verify(
        &std::fs::read(&record).unwrap(),
        &treatments_of(&intent).unwrap().unwrap(),
        &processes_of(&evidence),
    )
    .unwrap();
    assert_eq!((result.pairs, result.decision), (4, Decision::Keep));
    // Without the proxy election nothing shows the CPU was not power-limited, whatever frequencies were seen: no guard
    // facts, no record (A50-03).
    let (_root, _study, path, _outcome) = run(false);
    assert!(!path.join(action_latency::FILE).exists());
}

/// The runtime's own archivers produce the controller's and the worker's accounts: the controller's journal writes
/// (through the real durable writer) are tapped, the worker's audit file is read, and at study end both are archived
/// beside the study, so the study qualifies and replays without any hand-written copy. Without a worker audit that
/// shows the action, the same study does not qualify.
#[test]
fn the_runtimes_archivers_make_the_controllers_and_the_workers_accounts_that_the_replay_joins() {
    use std::io::Write;

    use crate::autotune::{
        controller_journal::write_controller_journal_record,
        research::evidence_archive::{JournalArchive, SharedJournalArchive, install_journal_tap},
    };
    let _turn = crate::autotune::research::evidence_archive::TAP_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let run = |worker_shows_the_action: bool, partial: bool| {
        let (root, runner, study, gate, _parent) = build(&unit().definition_sha256);
        let archive: SharedJournalArchive =
            std::sync::Arc::new(std::sync::Mutex::new(JournalArchive::default()));
        install_journal_tap(&archive);
        let scratch = tempfile::tempdir().unwrap();
        let (journal_path, audit_path) = (
            scratch.path().join("controller_journal.json"),
            scratch.path().join("actions.jsonl"),
        );
        std::fs::File::create(&audit_path).unwrap();
        let mut runner = runner.with_provenance(archive, audit_path.clone());
        let (journal_for_hook, audit_for_hook) = (journal_path.clone(), audit_path.clone());
        // The worker's export is one hash chain across every transaction it writes.
        let export = std::sync::Arc::new(std::sync::Mutex::new(
            crate::autotune::research::evidence_producers::WorkerExport::default(),
        ));
        ON_ACT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |target, at| {
                // The controller walks the transaction to reverted through its real durable journal writer.
                for mut value in
                    crate::autotune::research::evidence_producers::controller_journal_history(
                        &format!("exp-{:?}", target.pid),
                        "cpu-affinity-profile:game-main",
                        (target.pid.as_u32(), target.start_ticks),
                        (at, at + 1),
                    )
                {
                    value["boot_id"] =
                        serde_json::json!(stutter_core::boot::current_boot_id().unwrap());
                    write_controller_journal_record(
                        &journal_for_hook,
                        &serde_json::from_value(value).unwrap(),
                    )
                    .unwrap();
                }
                if worker_shows_the_action {
                    // The worker appends the lifecycle of the transaction it issued to its research export.
                    let mut export = export.lock().unwrap();
                    let before = export.records().len();
                    export.transaction(
                        &crate::autotune::research::evidence_producers::worker_transaction_of(
                            &format!("exp-{:?}", target.pid),
                        ),
                        "cpu-affinity-profile:game-main",
                        (target.pid.as_u32(), target.start_ticks),
                        (at, at + 1, at + 1),
                    );
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&audit_for_hook)
                        .unwrap();
                    for record in &export.records()[before..] {
                        writeln!(file, "{record}").unwrap();
                    }
                }
            }));
        });
        FIXED_SESSIONS.set(true);
        let held =
            partial.then(|| fail_on_a_partial_journal(&mut runner, &study, &gate, root.path()));
        let outcome = run_acting(&mut runner, &study, &gate);
        for (file, bytes) in held.into_iter().flatten() {
            assert!(
                std::fs::read(&file).ok() == Some(bytes),
                "gone or changed: {}",
                file.display()
            );
        }
        ON_ACT.with(|hook| *hook.borrow_mut() = None);
        crate::autotune::controller_journal::set_journal_tap(None);
        let path = root.path().join("studies").join(&study.study_sha256[..16]);
        let kept_apart = path.join(super::super::resident::UNSEALED_FILE);
        assert!(!kept_apart.exists(), "every applied attempt completed");
        runner
            .archive_unsealed(&std::fs::File::open(&path).unwrap(), &[])
            .unwrap();
        let note: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&kept_apart).unwrap()).unwrap();
        super::retried::different_unsealed_note_is_refused(&runner, &path);
        assert_eq!(note["processes"].as_array().unwrap().len(), 4, "{note}");
        assert_eq!(note["controller"].as_array().unwrap().len(), 3 * 4);
        assert_eq!(
            note["worker"]
                .as_array()
                .is_some_and(|items| !items.is_empty()),
            worker_shows_the_action,
            "{note}"
        );
        (outcome, path, root)
    };
    // The archivers wrote both accounts, and the replay (the same function the live outcome uses) joins them.
    let (outcome, path, _root) = run(true, false);
    assert_eq!(outcome.stage_evidence, Some(true));
    for file in ["controller-journal.json", "worker-transactions.json"] {
        assert!(path.join(file).is_file(), "{file} was archived");
    }
    let journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("controller-journal.json")).unwrap())
            .unwrap();
    assert_eq!(
        journal.as_array().unwrap().len(),
        3 * 4,
        "applying, measuring and the verified end of every treated attempt"
    );
    // A worker audit that never shows the action leaves the study without its corroboration.
    let (outcome, _path, _root) = run(false, false);
    assert_eq!(outcome.stage_evidence, Some(false));
    // A copy cut short before the restore never stands in for the whole journal.
    let (outcome, path, _root) = run(true, true);
    assert_eq!(outcome.stage_evidence, Some(true));
    let journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("controller-journal.json")).unwrap())
            .unwrap();
    assert_eq!(journal.as_array().unwrap().len(), 3 * 4);
}

/// The abstention's planner observation comes from the runtime's own decision stream: with the planner evaluating the
/// game process and never offering the action, the study is a justified abstention with no hand-written file; with the
/// action offered but never applied, or with the planner never watching, it is not.
#[test]
fn a_justified_abstention_stands_on_the_planner_observation_the_runtime_derived_from_its_decisions()
{
    use crate::autotune::research::resident_observer::SharedResident;
    let run = |offer: Option<&'static str>, watch: bool| {
        let (root, runner, study, _gate, _parent) = build(&unit().definition_sha256);
        // The fixture sessions sit at synthetic unix times: the observers stamp their epochs from a clock that walks them.
        crate::autotune::research::resident_observer::TEST_CLOCK
            .with(|clock| clock.set(Some(super::latency_fixtures::clock())));
        let resident: SharedResident = Default::default();
        let mut runner = runner.with_resident(resident.clone());
        let outcome = 'run: {
            for _ in 0..20_000 {
                if let Some(outcome) = runner.poll(&study, 100).unwrap() {
                    break 'run outcome;
                }
                let mut guard = resident.lock().unwrap();
                if let (true, Some(target)) = (watch, guard.target()) {
                    let planner = offer
                        .map(crate::autotune::research::resident_observer::tests::offering)
                        .unwrap_or_default();
                    // The scheduler events the runtime also handles for the game, so the window is a direct observation.
                    let mut histogram = crate::metrics::LatencyHistogram::new();
                    for _ in 0..10 {
                        histogram.record(500_000);
                    }
                    guard.observe_intervals(
                        &[crate::metrics::IntervalRecord {
                            psi_read: true,
                            process_pid: Some(target.pid.as_u32()),
                            process_start_ticks: Some(target.start_ticks),
                            class: crate::process_tree::TaskClass::Game,
                            samples: 10,
                            max_ns: 500_000,
                            histogram: histogram.snapshot(),
                            ..Default::default()
                        }],
                        0,
                    );
                    for _ in 0..20 {
                        guard.observe_decision(Some(target.pid.as_u32()), Some(&planner));
                    }
                }
            }
            panic!("the study never ended");
        };
        (outcome, root)
    };
    let (outcome, _root) = run(None, true);
    assert!(outcome.action_not_indicated);
    let (offered, _root) = run(Some("cpu_affinity_profile"), true);
    assert!(
        !offered.action_not_indicated,
        "the planner offered the action"
    );
    let (unwatched, _root) = run(None, false);
    assert!(
        !unwatched.action_not_indicated,
        "the planner was never seen evaluating the game"
    );
}

#[path = "driver_attempts_long_qualified_boundary_tests.rs"]
mod boundary_tests;

#[path = "driver_attempts_long_qualified_replay_tests.rs"]
mod replay_tests;
