use super::*;

/// An action study during which the controller never applies the action is a justified abstention, not a
/// qualified action and not a failure: its own record replays, and the gates need the control beside it.
#[test]
fn a_study_in_which_the_action_was_never_applied_is_a_replayable_justified_abstention() {
    use crate::autotune::research::{
        child_judgement::verify_qualification, child_ledger::Disposition,
    };
    let (root, mut runner, study, _gate, parent) = build(&unit().definition_sha256);
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    // The planner's own sealed observation: it watched every attempt and never proposed the action.
    let study_path = root.path().join("studies").join(&study.study_sha256[..16]);
    let attempts: Vec<_> = (0..8u32)
        .map(|slot| {
            let process = attempt_process(slot);
            serde_json::json!({
                "slot": slot,
                "process": { "pid": process.pid, "start_ticks": process.start_ticks, "uid": process.uid },
                "start_unix": 5_010, "end_unix": 6_190,
                "evaluations": 600, "candidates": 0, "lost": 0, "source_quality": "direct",
            })
        })
        .collect();
    let planner = study_path.join(crate::autotune::research::planner_observation::FILE);
    std::fs::write(
        &planner,
        serde_json::to_vec(&serde_json::json!({
            "schema": 1, "action": "CpuAffinityProfile", "attempts": attempts,
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&planner, std::fs::Permissions::from_mode(0o600)).unwrap();
    // The raw windows the observation is checked against.
    let raw: Vec<_> = (0..8u32)
        .map(|slot| {
            let process = attempt_process(slot);
            super::latency_fixtures::raw_planner_window(
                (process.pid, process.start_ticks, process.uid),
                slot,
                5_010,
                6_190,
            )
        })
        .collect();
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &study_path,
        crate::autotune::research::resident_observer::WINDOWS_FILE,
        &raw,
    );
    // No `act`: the controller saw nothing to do for the whole study.
    let outcome = run_to_end(&mut runner, &study);
    assert_eq!(outcome.stage_evidence, Some(false));
    assert!(outcome.action_not_indicated);
    let run = judge(&study, &outcome);
    assert_eq!(
        (run.result, run.reason),
        (StudyResult::Unqualified, "ActionNotIndicated")
    );
    let path = root.path().join("studies").join(&study.study_sha256[..16]);
    let dir = std::fs::File::open(&path).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("report.json")).unwrap()).unwrap();
    let disposition = Disposition {
        study_sha256: study.study_sha256.clone(),
        profile: study.profile,
        stage: study.stage,
        result: Some(StudyResult::Unqualified),
        reason: "ActionNotIndicated".into(),
    };
    let uid = crate::syscall::geteuid();
    let check = |disposition: &Disposition| {
        verify_qualification(&dir, uid, &parent, disposition, &report, true, true)
    };
    check(&disposition).unwrap();
    // Receipts beside a claimed abstention mean an action was applied: the claim is contradicted.
    std::fs::write(path.join("action-receipts.json"), b"[]").unwrap();
    assert!(check(&disposition).is_err());
}
