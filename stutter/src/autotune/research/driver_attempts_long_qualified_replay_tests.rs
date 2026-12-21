use super::*;
/// A sealed latency measurement lets the shared judgement qualify the study, and the replay agrees with it.
#[test]
fn a_long_action_study_with_its_sealed_latency_measurement_qualifies_and_replays() {
    use std::os::unix::fs::PermissionsExt;

    use crate::autotune::research::{
        action_latency,
        child_verify::AttemptProcess,
        treatment::{Treatment, treatments_of},
    };
    let (root, mut runner, study, gate, parent) = build(&unit().definition_sha256);
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    let path = root.path().join("studies").join(&study.study_sha256[..16]);
    let intent: ResearchIntentV1 =
        serde_json::from_slice(&std::fs::read(path.join("intent.json")).unwrap()).unwrap();
    let schedule = treatments_of(&intent).unwrap().unwrap();
    let process = |slot: u32| AttemptProcess {
        slot,
        pid: attempt_process(slot).pid,
        start_ticks: attempt_process(slot).start_ticks,
        uid: attempt_process(slot).uid,
        started_unix: 5_000,
        completed_unix: 6_200,
    };
    let processes: Vec<_> = (0..schedule.len() as u32).map(process).collect();
    // The gate holds the action 300 s in each treated attempt, starting at its sampled bracket second.
    let receipts: Vec<serde_json::Value> = processes
        .iter()
        .filter(|p| schedule[p.slot as usize] == Treatment::On)
        .map(|p| {
            let applied_unix = 5_101 + 10 * u64::from(p.slot);
            let settled_unix = 5_401 + 10 * u64::from(p.slot);
            let measure_from_unix = applied_unix + 9;
            let measure_until_unix = settled_unix - 11;
            let [applied_clock, settled_clock] = super::super::super::latency_fixtures::gate_clocks(
                (101 + 10 * u64::from(p.slot)) * 1_000,
                (401 + 10 * u64::from(p.slot)) * 1_000,
                5_000,
            );
            let measure_from_clock = super::super::super::latency_fixtures::gate_boundary_clocks(
                measure_from_unix,
                5_000,
            );
            let measure_until_clock = super::super::super::latency_fixtures::gate_boundary_clocks(
                measure_until_unix,
                5_000,
            );
            serde_json::json!({ "pid": p.pid, "start_ticks": p.start_ticks,
                                "applied_unix": applied_unix, "measure_from_unix": measure_from_unix,
                                "measure_until_unix": measure_until_unix, "settled_unix": settled_unix,
                                "applied_clock": applied_clock, "settled_clock": settled_clock,
                                "measure_from_clock": measure_from_clock, "measure_until_clock": measure_until_clock })
        })
        .collect();
    // The windows the collectors counted: the tail is the action's effect in an attempt treated On.
    let windows = |off_tail: u64, on_tail: u64| -> Vec<_> {
        processes
            .iter()
            .map(|p| {
                let tail = if schedule[p.slot as usize] == Treatment::On {
                    on_tail
                } else {
                    off_tail
                };
                super::super::latency_fixtures::fixture_window(
                    attempt_process(p.slot),
                    p.slot,
                    5_000,
                    6_200,
                    tail,
                )
            })
            .collect()
    };
    let record = |off_tail: u64, on_tail: u64| -> Vec<u8> {
        crate::autotune::research::driver_attempts::resident::latency_document(
            &schedule,
            &processes,
            &receipts,
            &windows(off_tail, on_tail),
        )
        .unwrap_or_else(|| panic!("the collectors' windows make a valid record"))
    };
    super::super::retried::check(&schedule, &processes, &receipts, &windows);
    // The raw windows the record derives from, beside the study, as the resident runtime keeps them.
    super::super::latency_fixtures::write_guard_events(&path, &windows(20_000_000, 1_500_000));
    let raw: Vec<_> = windows(20_000_000, 1_500_000)
        .iter()
        .map(crate::autotune::research::resident_observer::window_record)
        .collect();
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &path,
        crate::autotune::research::resident_observer::WINDOWS_FILE,
        &raw,
    );
    let file = path.join(action_latency::FILE);
    std::fs::write(&file, record(20_000_000, 1_500_000)).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let outcome = run_acting(&mut runner, &study, &gate);
    assert!(
        outcome.action_metric_valid,
        "the sealed measurement is a valid one: {outcome:?}"
    );
    let run = judge(&study, &outcome);
    assert_eq!(
        (run.result, run.reason),
        (StudyResult::Qualified, ""),
        "{outcome:?}"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("report.json")).unwrap()).unwrap();
    let disposition = crate::autotune::research::child_ledger::Disposition {
        study_sha256: study.study_sha256.clone(),
        profile: study.profile,
        stage: study.stage,
        result: Some(StudyResult::Qualified),
        reason: String::new(),
    };
    let dir = std::fs::File::open(&path).unwrap();
    let replayed = crate::autotune::research::child_judgement::verify_qualification(
        &dir,
        crate::syscall::geteuid(),
        &parent,
        &disposition,
        &report,
        true,
        true,
    );
    assert!(replayed.is_ok(), "{replayed:?}");
    // Replay over the same bytes; a worse tail is still a valid measurement but decides Revert, never Keep.
    let bytes = std::fs::read(&file).unwrap();
    let result = action_latency::verify(&bytes, &schedule, &processes).unwrap();
    assert_eq!(
        (result.pairs, result.decision),
        (4, action_latency::Decision::Keep)
    );
    let worse =
        action_latency::verify(&record(1_500_000, 20_000_000), &schedule, &processes).unwrap();
    assert_eq!(worse.decision, action_latency::Decision::Revert);
    // A record that names another process cannot stand for these attempts.
    let mut stranger = process(0);
    stranger.pid = stutter_core::ids::Pid::new(1);
    let mut moved = processes.clone();
    moved[0] = stranger;
    assert!(action_latency::verify(&bytes, &schedule, &moved).is_err());

    // The archived raw windows are what the child replays: rewritten with another tail, the sealed record no longer
    // qualifies, whatever label the producer put on it.
    let tampered: Vec<_> = windows(1_500_000, 20_000_000)
        .iter()
        .map(crate::autotune::research::resident_observer::window_record)
        .collect();
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &path,
        crate::autotune::research::resident_observer::WINDOWS_FILE,
        &tampered,
    );
    let replayed = crate::autotune::research::child_judgement::verify_qualification(
        &dir,
        crate::syscall::geteuid(),
        &parent,
        &disposition,
        &report,
        true,
        true,
    );
    assert!(replayed.is_err(), "a rewritten raw window still qualified");
}
